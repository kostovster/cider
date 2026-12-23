//! `/api/movies/{id}/files` — the imported-file surface for the movies UI.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use cider_common::api::AppQuery;
use cider_common::error::CiderError;
use cider_core::{MediaType, MovieHistoryKind};
use cider_storage::{NewMovieHistory, Storage};

use crate::config_routes::time;
use crate::file_delete::{self, DeleteFileOutcome, DeleteFileParams, DeletePurpose};
use crate::movie_routes::handlers;
use crate::movie_routes::port::MovieLibrary;
use crate::movie_routes::view::MovieFileView;
use crate::search_missing;
use crate::ws::{EventHub, LibraryAction, LibraryChange};

/// `GET /api/movies/{id}/files` — list the imported files backing a movie.
#[utoipa::path(
    get,
    path = "/api/movies/{id}/files",
    tag = "movies",
    params(("id" = i64, Path, description = "Movie id")),
    responses(
        (status = 200, description = "Files backing the movie", body = [MovieFileView]),
        (status = 404, description = "No such movie")
    ),
    security(("api_key" = []))
)]
pub async fn list_movie_files(
    State(storage): State<Storage>,
    Path(id): Path<i64>,
) -> Result<Json<Vec<MovieFileView>>, CiderError> {
    if storage.movies().by_id(id).await?.is_none() {
        return Err(CiderError::NotFound);
    }
    let files = storage.movie_files().by_movie(id).await?;
    Ok(Json(files.into_iter().map(MovieFileView::from).collect()))
}

/// `DELETE /api/movies/{id}/files/{file_id}` — remove one imported file.
///
/// 404 when the movie does not exist, when the file does not exist, when the
/// file exists but belongs to a different movie or is not the echoed one (the
/// id now names another file), or when it is removed or replaced while the
/// delete runs. With `delete_from_disk=true` the on-disk file is removed first,
/// only when it lies in a movies root folder (409 with nothing removed
/// otherwise; a file already gone counts as removed); the row delete, its
/// `deleted` history row and any blocklist entry then commit together or not at
/// all. A storage failure therefore leaves the database unchanged, though with
/// `delete_from_disk=true` the file may already be gone from disk; retrying
/// completes the delete.
///
/// `get_another_copy=true` monitors the movie in that same commit and then
/// searches it on a task of its own, which the answer does not wait for.
#[utoipa::path(
    delete,
    path = "/api/movies/{id}/files/{file_id}",
    tag = "movies",
    params(
        ("id" = i64, Path, description = "Movie id"),
        ("file_id" = i64, Path, description = "Movie-file id"),
        DeleteFileParams
    ),
    responses(
        (status = 200, description = "Deleted", body = DeleteFileOutcome),
        (status = 400, description = "Missing or malformed query (path and size_bytes are required)"),
        (status = 404, description = "No such movie or file"),
        (status = 409, description = "The file lies outside every reachable movies root folder; nothing deleted"),
        (status = 503, description = "Another copy was asked for and the movie library is not configured; nothing deleted")
    ),
    security(("api_key" = []))
)]
pub async fn delete_movie_file(
    State(library): State<Option<Arc<dyn MovieLibrary>>>,
    State(storage): State<Storage>,
    State(hub): State<EventHub>,
    Path((id, file_id)): Path<(i64, i64)>,
    params: AppQuery<DeleteFileParams>,
) -> Result<Json<DeleteFileOutcome>, CiderError> {
    let params = params.into_inner();
    let purpose = params.purpose();
    let searched_by = purpose
        .gets_another()
        .then(|| handlers::require(library))
        .transpose()?;
    let files = storage.movie_files();
    let file = files
        .by_id(file_id)
        .await?
        .filter(|file| file.movie_id == id && params.echo(&file.path, file.size_bytes))
        .ok_or(CiderError::NotFound)?;
    let origin = file_delete::resolve_origin(&storage, purpose, file.grab_id).await?;
    let outcome = file_delete::commit(
        &storage,
        MediaType::Movies,
        file_id,
        &file.path,
        purpose,
        origin.as_ref(),
        async |now, asked| {
            let history = NewMovieHistory {
                movie_id: id,
                event: MovieHistoryKind::Deleted,
                detail: Some(deleted_detail(&file.path, purpose)),
                created_at: now,
            };
            files
                .delete_recorded(file_id, &file.path, file.grab_id, &history, asked)
                .await
        },
    )
    .await?;
    file_delete::trace("movie", id, file_id, &file.path, purpose, origin.as_ref());
    hub.publish_library(LibraryChange::new(
        MediaType::Movies,
        LibraryAction::Changed,
        id,
    ));
    if let Some(library) = searched_by {
        search_missing::start_after_add(hub, MediaType::Movies, id, async move {
            library.search_missing(id, time::now_whole_second()).await
        });
    }
    Ok(Json(outcome))
}

// The `movie_history.detail` for a manual delete: the path that went and whether it left the disk, so the row answers "what happened to my file?" without a second lookup.
fn deleted_detail(path: &str, purpose: DeletePurpose) -> String {
    let disposition = if purpose.leaves_disk() {
        "removed from disk"
    } else {
        "row removed, file left on disk"
    };
    format!("operator deleted {path} ({disposition})")
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use std::path::PathBuf;

    use axum::Json;
    use axum::extract::{Path, State};
    use axum::http::StatusCode;
    use cider_common::api::AppQuery;
    use cider_common::error::CiderError;
    use cider_core::{
        GrabStatus, GrabTargetKind, MediaType, MovieFile, MovieHistory, MovieHistoryKind,
        QualityTier, TmdbId,
    };
    use cider_storage::test_util::{TestStorage, at, storage};
    use cider_storage::{
        BlocklistEntry, BlocklistKind, GrabTarget, GrabbedBy, NewBlocklistEntry, NewGrab, NewMovie,
        NewRootFolder, Storage,
    };
    use cider_test_support::file_grab_link::FileTable;
    use jiff::Timestamp;
    use tempfile::TempDir;
    use tokio::sync::Semaphore;
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

    use super::{
        Arc, DeleteFileOutcome, DeleteFileParams, EventHub, LibraryAction, LibraryChange,
        MovieLibrary,
    };
    use crate::movie_routes::test_fake::FakeMovieLibrary;
    use crate::ws::ServerEvent;

    const RELEASE_ID: &str = "release-that-landed";
    const RELEASE_TITLE: &str = "The Odyssey The Making Of An Epic 2026 1080p WEBRip";
    const NOT_OPTED_IN: DeleteFileOutcome = DeleteFileOutcome {
        blocklisted: false,
        blocklist_unresolved: false,
    };
    const BLOCKLISTED: DeleteFileOutcome = DeleteFileOutcome {
        blocklisted: true,
        blocklist_unresolved: false,
    };
    const UNRESOLVED: DeleteFileOutcome = DeleteFileOutcome {
        blocklisted: false,
        blocklist_unresolved: true,
    };
    const MISSING_GRAB_ID: i64 = 999;

    #[derive(Debug, PartialEq, Eq)]
    struct DeleteFootprint {
        files: Vec<MovieFile>,
        history: Vec<MovieHistory>,
        blocklist: Vec<BlocklistEntry>,
    }

    #[tokio::test]
    async fn a_manual_delete_writes_a_history_row() {
        let TestStorage { storage, dir } = storage().await;
        let (movie_id, file_id) = seeded_movie_with_file(&storage, &dir).await;

        let outcome = delete_movie_file(
            State(storage.clone()),
            Path((movie_id, file_id)),
            listed(&storage, file_id, false).await,
        )
        .await
        .expect("delete");
        assert_eq!(NOT_OPTED_IN, outcome.0);

        let history = storage
            .movie_history()
            .by_movie(movie_id)
            .await
            .expect("history");
        let deleted: Vec<_> = history
            .iter()
            .filter(|row| row.event == MovieHistoryKind::Deleted)
            .collect();
        assert_eq!(1, deleted.len(), "the delete is visible in the history");
        assert!(
            deleted[0]
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("left on disk")),
            "the row records the disposition: {:?}",
            deleted[0].detail
        );
    }

    #[tokio::test]
    async fn opting_in_blocklists_the_release_the_file_came_from() {
        let TestStorage { storage, dir } = storage().await;
        let (movie_id, file_id) = seeded_movie_with_file(&storage, &dir).await;
        seeded_imported_grab(&storage, movie_id).await;

        let outcome = delete_movie_file(
            State(storage.clone()),
            Path((movie_id, file_id)),
            listed(&storage, file_id, true).await,
        )
        .await
        .expect("delete");
        assert!(outcome.0.blocklisted);
        assert!(!outcome.0.blocklist_unresolved);

        let listed = storage.blocklist().list().await.expect("blocklist");
        assert_eq!(1, listed.len());
        assert_eq!(RELEASE_ID, listed[0].release_id);
        assert_eq!(Some(RELEASE_TITLE.to_owned()), listed[0].title);
    }

    #[tokio::test]
    async fn opting_out_leaves_the_release_acquirable() {
        let TestStorage { storage, dir } = storage().await;
        let (movie_id, file_id) = seeded_movie_with_file(&storage, &dir).await;
        seeded_imported_grab(&storage, movie_id).await;

        let outcome = delete_movie_file(
            State(storage.clone()),
            Path((movie_id, file_id)),
            listed(&storage, file_id, false).await,
        )
        .await
        .expect("delete");
        assert_eq!(NOT_OPTED_IN, outcome.0);

        assert!(
            storage
                .blocklist()
                .list()
                .await
                .expect("blocklist")
                .is_empty(),
            "deleting a good file must not poison its release"
        );
    }

    #[tokio::test]
    async fn opting_in_with_no_originating_grab_still_deletes() {
        // A manually placed file has no grab to resolve; failing the delete over
        // that would leave the operator unable to remove the file at all.
        let TestStorage { storage, dir } = storage().await;
        let (movie_id, file_id) = seeded_movie_with_file(&storage, &dir).await;

        let outcome = delete_movie_file(
            State(storage.clone()),
            Path((movie_id, file_id)),
            listed(&storage, file_id, true).await,
        )
        .await
        .expect("delete succeeds without an originating grab");
        assert!(!outcome.0.blocklisted, "nothing was blocklisted");
        assert!(
            outcome.0.blocklist_unresolved,
            "and the operator is told the opt-in found nothing to act on"
        );

        assert!(
            storage
                .blocklist()
                .list()
                .await
                .expect("blocklist")
                .is_empty()
        );
        assert!(
            storage
                .movie_files()
                .by_movie(movie_id)
                .await
                .expect("files")
                .is_empty()
        );
    }

    #[tokio::test]
    async fn opting_in_blocklists_the_deleted_files_own_release_not_the_newest() {
        // A movie holding files from two landed releases blocklisted its
        // newest landed release whichever file the operator deleted.
        let TestStorage { storage, dir } = storage().await;
        let (movie_id, first_file) = seeded_movie_with_file(&storage, &dir).await;
        let second_file = seeded_second_file(&storage, &dir, movie_id).await;
        let first_grab = movie_grab(&storage, movie_id, "rid-first", GrabStatus::Imported, 2).await;
        let second_grab =
            movie_grab(&storage, movie_id, "rid-second", GrabStatus::Imported, 3).await;
        link_file(&storage, first_file, Some(first_grab)).await;
        link_file(&storage, second_file, Some(second_grab)).await;

        let outcome = delete_movie_file(
            State(storage.clone()),
            Path((movie_id, first_file)),
            listed(&storage, first_file, true).await,
        )
        .await
        .expect("delete");

        assert_eq!(
            (BLOCKLISTED, vec!["rid-first".to_owned()]),
            (outcome.0, blocklisted_releases(&storage).await),
            "the deleted file's own release is blocklisted, not the movie's newest",
        );
    }

    #[tokio::test]
    async fn a_file_that_names_no_grab_blocklists_nothing_whatever_else_its_movie_landed() {
        let TestStorage { storage, dir } = storage().await;
        let (movie_id, scanned) = seeded_movie_with_file(&storage, &dir).await;
        let second = seeded_second_file(&storage, &dir, movie_id).await;
        let landed = movie_grab(&storage, movie_id, "rid-landed", GrabStatus::Imported, 2).await;
        link_file(&storage, second, Some(landed)).await;
        let plain = delete_movie_file(
            State(storage.clone()),
            Path((movie_id, scanned)),
            listed(&storage, scanned, true).await,
        )
        .await
        .expect("delete");
        let rescanned = movie_file_at(&storage, movie_id, &dir.path().join("rescanned.mkv")).await;
        let (library, _steps) = searching_library();

        let another = super::delete_movie_file(
            State(Some(library)),
            State(storage.clone()),
            State(EventHub::new()),
            Path((movie_id, rescanned)),
            DeleteFileParams::getting_another(&file_path(&storage, rescanned).await, 5),
        )
        .await
        .expect("delete");

        assert_eq!(
            (UNRESOLVED, UNRESOLVED, Vec::<String>::new()),
            (plain.0, another.0, blocklisted_releases(&storage).await),
            "the release that landed the other file is not blamed, and the caller is told",
        );
    }

    #[tokio::test]
    async fn opting_in_on_a_file_whose_grab_is_still_open_blocklists_nothing() {
        // Blocklisting a grab that is still open would let its download, still
        // present, import the file again on the next tick.
        let TestStorage { storage, dir } = storage().await;
        let (movie_id, file_id) = seeded_movie_with_file(&storage, &dir).await;
        movie_grab(&storage, movie_id, "rid-landed", GrabStatus::Imported, 2).await;
        let open = movie_grab(&storage, movie_id, "rid-open", GrabStatus::Grabbed, 3).await;
        link_file(&storage, file_id, Some(open)).await;

        let outcome = delete_movie_file(
            State(storage.clone()),
            Path((movie_id, file_id)),
            listed(&storage, file_id, true).await,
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
    async fn opting_in_on_a_file_linked_to_a_missing_grab_blocklists_nothing() {
        let TestStorage { storage, dir } = storage().await;
        let (movie_id, file_id) = seeded_movie_with_file(&storage, &dir).await;
        movie_grab(&storage, movie_id, "rid-landed", GrabStatus::Imported, 2).await;
        cider_test_support::file_grab_link::link_file_to_missing_grab(
            &storage,
            FileTable::Movie,
            file_id,
            MISSING_GRAB_ID,
        )
        .await;

        let outcome = delete_movie_file(
            State(storage.clone()),
            Path((movie_id, file_id)),
            listed(&storage, file_id, true).await,
        )
        .await
        .expect("delete");

        assert_eq!(
            (UNRESOLVED, Vec::<String>::new()),
            (outcome.0, blocklisted_releases(&storage).await),
            "a link to a grab row that is gone answers unresolved and never falls back \
             to the movie's newest landed release",
        );
    }

    #[tokio::test]
    async fn a_failed_history_write_applies_nothing() {
        let TestStorage { storage, dir } = storage().await;
        let (movie_id, file_id) = seeded_movie_with_file(&storage, &dir).await;
        let before = delete_footprint(&storage, movie_id).await;
        cider_test_support::fail_inserts(&storage, "movie_history").await;

        let err = delete_movie_file(
            State(storage.clone()),
            Path((movie_id, file_id)),
            listed(&storage, file_id, false).await,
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
            delete_footprint(&storage, movie_id).await,
            "a delete whose history write fails keeps the file row and adds no history or blocklist row",
        );
    }

    #[tokio::test]
    async fn a_file_outside_every_movies_root_is_refused_and_kept() {
        let TestStorage { storage, dir } = storage().await;
        let (movie_id, _inside) = seeded_movie_with_file(&storage, &dir).await;
        let outside = TempDir::new().expect("a folder outside every root");
        let path = outside.path().join("elsewhere.mkv");
        std::fs::write(&path, b"video").expect("write fixture file");
        let file_id = movie_file_at(&storage, movie_id, &path).await;
        let before = delete_footprint(&storage, movie_id).await;

        let refused = delete_movie_file(
            State(storage.clone()),
            Path((movie_id, file_id)),
            from_disk(&path),
        )
        .await
        .map(|outcome| outcome.0);

        assert_eq!(
            (Some(StatusCode::CONFLICT), true, before),
            (
                refused.err().map(|err| err.status()),
                path.exists(),
                delete_footprint(&storage, movie_id).await,
            ),
            "a file outside every movies root answers 409 and keeps the file and its row",
        );
    }

    #[tokio::test]
    async fn a_symlinked_file_inside_a_root_is_unlinked_and_its_target_kept() {
        let TestStorage { storage, dir } = storage().await;
        let (movie_id, _inside) = seeded_movie_with_file(&storage, &dir).await;
        let outside = TempDir::new().expect("a folder outside every root");
        let target = outside.path().join("target.mkv");
        std::fs::write(&target, b"video").expect("write the link target");
        let link = dir.path().join("linked.mkv");
        std::os::unix::fs::symlink(&target, &link).expect("symlink inside the root");
        let file_id = movie_file_at(&storage, movie_id, &link).await;

        let outcome = delete_movie_file(
            State(storage.clone()),
            Path((movie_id, file_id)),
            from_disk(&link),
        )
        .await
        .map(|outcome| outcome.0);

        assert_eq!(
            (Some(NOT_OPTED_IN), false, true),
            (
                outcome.ok(),
                link.symlink_metadata().is_ok(),
                target.exists()
            ),
            "the link is removed and the file it points at is kept",
        );
    }

    #[tokio::test]
    async fn retrying_after_a_failed_history_write_completes_the_delete() {
        let TestStorage { storage, dir } = storage().await;
        let (movie_id, file_id) = seeded_movie_with_file(&storage, &dir).await;
        let path = PathBuf::from(
            storage
                .movie_files()
                .by_id(file_id)
                .await
                .expect("file reads back")
                .expect("the seeded file row exists")
                .path,
        );
        let from_disk = || DeleteFileParams::echoing(true, false, &path.to_string_lossy());
        cider_test_support::fail_inserts(&storage, "movie_history").await;
        delete_movie_file(
            State(storage.clone()),
            Path((movie_id, file_id)),
            from_disk(),
        )
        .await
        .expect_err("the first attempt fails on the armed history fault");
        assert!(
            !path.exists(),
            "the disk delete runs before the database writes, so the retry finds the file already gone",
        );
        cider_test_support::clear_insert_fault(&storage, "movie_history").await;

        let outcome = delete_movie_file(
            State(storage.clone()),
            Path((movie_id, file_id)),
            from_disk(),
        )
        .await
        .expect("the retried delete succeeds once the fault clears");
        assert_eq!(
            NOT_OPTED_IN, outcome.0,
            "the retried delete did not opt in, so it blocklists nothing"
        );
        // Deliberately partial: `blocklist` is skipped (this delete did not opt
        // in), and history rows are compared by `event` only; their `id`,
        // `movie_id`, `detail` and `created_at` are not what the retry proves.
        let DeleteFootprint { files, history, .. } = delete_footprint(&storage, movie_id).await;
        assert_eq!(
            (Vec::new(), vec![MovieHistoryKind::Deleted]),
            (
                files,
                history.iter().map(|row| row.event).collect::<Vec<_>>()
            ),
            "the retry removes the file row and records exactly one delete",
        );
    }

    #[tokio::test]
    async fn a_failed_blocklist_write_rolls_back_the_row_delete_and_history() {
        let TestStorage { storage, dir } = storage().await;
        let (movie_id, file_id) = seeded_movie_with_file(&storage, &dir).await;
        seeded_imported_grab(&storage, movie_id).await;
        let before = delete_footprint(&storage, movie_id).await;
        cider_test_support::fail_inserts(&storage, "download_blocklist").await;

        let err = delete_movie_file(
            State(storage.clone()),
            Path((movie_id, file_id)),
            listed(&storage, file_id, true).await,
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
            delete_footprint(&storage, movie_id).await,
            "a delete whose blocklist write fails keeps the file row and adds no history row",
        );
    }

    #[tokio::test]
    async fn opting_in_over_a_reconciler_row_refreshes_it_as_the_operators() {
        // The reconciler may have blocklisted the release already. The opt-in
        // lands on that row instead of failing the whole
        // delete on the UNIQUE release id.
        let TestStorage { storage, dir } = storage().await;
        let (movie_id, file_id) = seeded_movie_with_file(&storage, &dir).await;
        seeded_imported_grab(&storage, movie_id).await;
        storage
            .blocklist()
            .insert(&NewBlocklistEntry {
                release_id: RELEASE_ID.to_owned(),
                title: Some(RELEASE_TITLE.to_owned()),
                target: None,
                reason: "stalled past the TTL".to_owned(),
                indexer: Some("rutracker".to_owned()),
                blocklisted_at: 100,
            })
            .await
            .expect("reconciler row");
        let started = Timestamp::now().as_second();

        let outcome = delete_movie_file(
            State(storage.clone()),
            Path((movie_id, file_id)),
            listed(&storage, file_id, true).await,
        )
        .await
        .expect("delete");

        assert_eq!(
            DeleteFileOutcome {
                blocklisted: true,
                blocklist_unresolved: false,
            },
            outcome.0,
            "the opt-in blocklists the release over the reconciler's row",
        );
        let listed = storage.blocklist().list().await.expect("blocklist");
        assert!(
            listed
                .first()
                .is_some_and(|entry| started <= entry.blocklisted_at),
            "the operator's delete refreshes the blocklist time: {listed:?}",
        );
        // `id` and the refreshed `blocklisted_at` (checked above) come from the
        // row itself.
        assert_eq!(
            vec![BlocklistEntry {
                id: listed[0].id,
                release_id: RELEASE_ID.to_owned(),
                title: Some(RELEASE_TITLE.to_owned()),
                target: Some(GrabTarget {
                    kind: GrabTargetKind::Movie,
                    id: movie_id,
                }),
                target_title: Some("The Odyssey".to_owned()),
                target_artist: None,
                reason: "deleted by operator".to_owned(),
                indexer: Some("rutracker".to_owned()),
                blocklisted_at: listed[0].blocklisted_at,
                kind: BlocklistKind::Permanent,
            }],
            listed,
            "the row reads as the operator's and keeps the indexer the grab did not record",
        );
    }

    #[tokio::test]
    async fn a_stale_path_echo_on_a_reused_id_deletes_nothing_and_answers_404() {
        // An upgrade deletes the replaced row and inserts the new file under
        // the freed id, so a page still listing the replaced file sends an id that
        // now names the upgrade. Its path echo no longer matches the row.
        let TestStorage { storage, dir } = storage().await;
        let (movie_id, file_id) = seeded_movie_with_file(&storage, &dir).await;
        seeded_imported_grab(&storage, movie_id).await;
        let replacement = std::path::PathBuf::from(file_path(&storage, file_id).await);
        let listed = dir.path().join("the-odyssey-720p.mkv");
        let before = delete_footprint(&storage, movie_id).await;

        let outcome = delete_movie_file(
            State(storage.clone()),
            Path((movie_id, file_id)),
            DeleteFileParams::echoing(true, true, &listed.to_string_lossy()),
        )
        .await;

        assert_eq!(
            (Err(StatusCode::NOT_FOUND), true, before),
            (
                outcome.map(|_| ()).map_err(|err| err.status()),
                replacement.exists(),
                delete_footprint(&storage, movie_id).await,
            ),
            "a delete echoing a path the row no longer holds answers 404, leaves the \
             replacement on disk, and writes no row",
        );
    }

    #[tokio::test]
    async fn a_stale_path_echo_answers_404_before_resolving_the_release_to_blocklist() {
        // The echo is compared right after the row is read. A release resolution
        // that errors (its table is gone here) must never be reached for a row
        // the page did not list.
        let TestStorage { storage, dir } = storage().await;
        let (movie_id, file_id) = seeded_movie_with_file(&storage, &dir).await;
        let listed = dir.path().join("the-odyssey-720p.mkv");
        cider_test_support::drop_table(&storage, "grab_history").await;

        let outcome = delete_movie_file(
            State(storage.clone()),
            Path((movie_id, file_id)),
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
        // The same name in another Unicode normalisation is another path.
        let TestStorage { storage, dir } = storage().await;
        let (movie_id, _odyssey) = seeded_movie_with_file(&storage, &dir).await;
        let on_disk = dir
            .path()
            .join("Am\u{e9}lie (2001) \u{2014} \u{30a2}\u{30e1}\u{30ea}.mkv");
        std::fs::write(&on_disk, b"video").expect("write fixture file");
        let file_id = storage
            .movie_files()
            .insert(&cider_storage::test_util::movie_file(
                movie_id,
                on_disk.to_string_lossy().into_owned(),
                5,
                QualityTier::WebDl1080p,
                at(3),
            ))
            .await
            .expect("non-ASCII movie file")
            .id;
        let decomposed = dir
            .path()
            .join("Ame\u{301}lie (2001) \u{2014} \u{30a2}\u{30e1}\u{30ea}.mkv");

        let mismatch = delete_movie_file(
            State(storage.clone()),
            Path((movie_id, file_id)),
            DeleteFileParams::echoing(true, false, &decomposed.to_string_lossy()),
        )
        .await
        .map(|_| ())
        .map_err(|err| err.status());
        let kept = on_disk.exists();
        let exact = delete_movie_file(
            State(storage.clone()),
            Path((movie_id, file_id)),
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
    async fn getting_another_copy_deletes_blocklists_monitors_and_then_searches() {
        let TestStorage { storage, dir } = storage().await;
        let (movie_id, file_id) = seeded_movie_with_file(&storage, &dir).await;
        seeded_imported_grab(&storage, movie_id).await;
        unmonitor(&storage, movie_id).await;
        let path = PathBuf::from(file_path(&storage, file_id).await);
        let gate = Arc::new(Semaphore::new(0));
        let (steps_tx, mut steps) = unbounded_channel();
        let library = FakeMovieLibrary::default()
            .gate_searches(Arc::clone(&gate))
            .report_steps(steps_tx);
        let hub = EventHub::new();
        let mut frames = hub.subscribe();

        let outcome = super::delete_movie_file(
            State(Some(Arc::new(library))),
            State(storage.clone()),
            State(hub),
            Path((movie_id, file_id)),
            DeleteFileParams::getting_another(&path.to_string_lossy(), 5),
        )
        .await
        .expect("delete");
        let started = steps.recv().await.expect("a step");

        let after = delete_footprint(&storage, movie_id).await;
        assert_eq!(
            (
                BLOCKLISTED,
                format!("search {movie_id}"),
                false,
                Vec::new(),
                vec![Some(format!(
                    "operator deleted {} (removed from disk)",
                    path.display()
                ))],
                vec![RELEASE_ID.to_owned()],
                true,
            ),
            (
                outcome.0,
                started,
                path.exists(),
                after.files,
                after
                    .history
                    .into_iter()
                    .map(|row| row.detail)
                    .collect::<Vec<_>>(),
                blocklisted_releases(&storage).await,
                is_monitored(&storage, movie_id).await,
            ),
            "the answer comes while the search waits, and the search finds the file gone from \
             disk and library, its release blocklisted and the movie wanted",
        );
        assert_eq!(
            (Ok(changed(movie_id)), true),
            (frames.try_recv(), frames.try_recv().is_err()),
            "open pages are told once of the file that went"
        );
        gate.add_permits(1);
        assert_eq!(
            changed(movie_id),
            frames.recv().await.expect("a frame"),
            "and again once the search ended"
        );
    }

    fn changed(movie_id: i64) -> ServerEvent {
        ServerEvent::LibraryUpdate(LibraryChange::new(
            MediaType::Movies,
            LibraryAction::Changed,
            movie_id,
        ))
    }

    #[tokio::test]
    async fn deleting_a_file_tells_open_pages_of_its_movie_and_a_refused_one_no_page() {
        let TestStorage { storage, dir } = storage().await;
        let (movie_id, file_id) = seeded_movie_with_file(&storage, &dir).await;
        let hub = EventHub::new();
        let mut frames = hub.subscribe();
        let params = [
            DeleteFileParams::echoing(false, false, "/elsewhere.mkv"),
            listed(&storage, file_id, false).await,
        ];

        let mut told = Vec::new();
        for params in params {
            let _answer = super::delete_movie_file(
                State(None),
                State(storage.clone()),
                State(hub.clone()),
                Path((movie_id, file_id)),
                params,
            )
            .await;
            told.push(frames.try_recv().ok());
        }

        assert_eq!(vec![None, Some(changed(movie_id))], told);
    }

    #[tokio::test]
    async fn getting_another_copy_of_a_file_of_no_known_release_deletes_and_searches() {
        let TestStorage { storage, dir } = storage().await;
        let (movie_id, file_id) = seeded_movie_with_file(&storage, &dir).await;
        let path = file_path(&storage, file_id).await;
        let (library, mut steps) = searching_library();

        let outcome = super::delete_movie_file(
            State(Some(library)),
            State(storage.clone()),
            State(EventHub::new()),
            Path((movie_id, file_id)),
            DeleteFileParams::getting_another(&path, 5),
        )
        .await
        .expect("delete");

        assert_eq!(
            (UNRESOLVED, Some(format!("search {movie_id}")), false),
            (
                outcome.0,
                steps.recv().await,
                std::path::Path::new(&path).exists(),
            ),
            "the caller learns that the same release may come back",
        );
    }

    #[tokio::test]
    async fn getting_another_copy_with_no_library_configured_deletes_nothing() {
        let TestStorage { storage, dir } = storage().await;
        let (movie_id, file_id) = seeded_movie_with_file(&storage, &dir).await;
        seeded_imported_grab(&storage, movie_id).await;
        unmonitor(&storage, movie_id).await;
        let path = PathBuf::from(file_path(&storage, file_id).await);
        let before = delete_footprint(&storage, movie_id).await;

        let refused = delete_movie_file(
            State(storage.clone()),
            Path((movie_id, file_id)),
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
                delete_footprint(&storage, movie_id).await,
                is_monitored(&storage, movie_id).await,
            ),
            "nothing could search for another copy, so this one stays",
        );
    }

    #[tokio::test]
    async fn getting_another_copy_of_a_file_outside_every_root_changes_and_searches_nothing() {
        let TestStorage { storage, dir } = storage().await;
        let (movie_id, _held) = seeded_movie_with_file(&storage, &dir).await;
        seeded_imported_grab(&storage, movie_id).await;
        unmonitor(&storage, movie_id).await;
        let outside = TempDir::new().expect("a folder no root holds");
        let path = outside.path().join("elsewhere.mkv");
        std::fs::write(&path, b"video").expect("write fixture file");
        let file_id = movie_file_at(&storage, movie_id, &path).await;
        let before = delete_footprint(&storage, movie_id).await;
        let (library, mut steps) = searching_library();

        let refused = super::delete_movie_file(
            State(Some(library)),
            State(storage.clone()),
            State(EventHub::new()),
            Path((movie_id, file_id)),
            DeleteFileParams::getting_another(&path.to_string_lossy(), 5),
        )
        .await
        .map(|outcome| outcome.0)
        .map_err(|err| err.status());

        assert_eq!(
            (Err(StatusCode::CONFLICT), true, before, false, None),
            (
                refused,
                path.exists(),
                delete_footprint(&storage, movie_id).await,
                is_monitored(&storage, movie_id).await,
                steps.recv().await,
            ),
        );
    }

    #[tokio::test]
    async fn a_copy_that_took_the_listed_files_id_and_name_is_never_deleted_for_it() {
        let TestStorage { storage, dir } = storage().await;
        let (movie_id, file_id) = seeded_movie_with_file(&storage, &dir).await;
        seeded_imported_grab(&storage, movie_id).await;
        unmonitor(&storage, movie_id).await;
        let path = PathBuf::from(file_path(&storage, file_id).await);
        let before = delete_footprint(&storage, movie_id).await;
        let (library, mut steps) = searching_library();

        // The page listed a file of 9 bytes; the copy that replaced it holds 5.
        let mut stale: DeleteFileParams =
            DeleteFileParams::echoing(true, true, &path.to_string_lossy()).into_inner();
        stale.size_bytes = 9;
        let refused = [
            super::delete_movie_file(
                State(Some(library)),
                State(storage.clone()),
                State(EventHub::new()),
                Path((movie_id, file_id)),
                DeleteFileParams::getting_another(&path.to_string_lossy(), 9),
            )
            .await,
            delete_movie_file(
                State(storage.clone()),
                Path((movie_id, file_id)),
                AppQuery::new(stale),
            )
            .await,
        ]
        .map(|answer| answer.map(|outcome| outcome.0).map_err(|err| err.status()));

        assert_eq!(
            ([Err(StatusCode::NOT_FOUND); 2], true, before, false, None),
            (
                refused,
                path.exists(),
                delete_footprint(&storage, movie_id).await,
                is_monitored(&storage, movie_id).await,
                steps.recv().await,
            ),
            "neither delete touches the disk or the database, and nothing is searched",
        );
    }

    #[tokio::test]
    async fn a_delete_that_asks_for_no_other_copy_monitors_and_searches_nothing() {
        let TestStorage { storage, dir } = storage().await;
        let (movie_id, file_id) = seeded_movie_with_file(&storage, &dir).await;
        seeded_imported_grab(&storage, movie_id).await;
        unmonitor(&storage, movie_id).await;
        let path = file_path(&storage, file_id).await;
        let (library, mut steps) = searching_library();

        let outcome = super::delete_movie_file(
            State(Some(library)),
            State(storage.clone()),
            State(EventHub::new()),
            Path((movie_id, file_id)),
            DeleteFileParams::echoing(true, true, &path),
        )
        .await
        .expect("delete");

        assert_eq!(
            (BLOCKLISTED, false, None),
            (
                outcome.0,
                is_monitored(&storage, movie_id).await,
                steps.recv().await,
            ),
        );
    }

    async fn file_path(storage: &Storage, file_id: i64) -> String {
        storage
            .movie_files()
            .by_id(file_id)
            .await
            .expect("file reads back")
            .expect("the seeded file row exists")
            .path
    }

    // Seed one movie with one imported file; return `(movie_id, file_id)`.
    async fn seeded_movie_with_file(storage: &Storage, dir: &TempDir) -> (i64, i64) {
        let root_folder_id = storage
            .root_folders()
            .create(&NewRootFolder {
                path: dir.path().to_string_lossy().into_owned(),
                media_type: MediaType::Movies,
                created_at: at(1),
            })
            .await
            .expect("root folder")
            .id;
        let quality_profile_id = storage
            .quality_profiles()
            .list()
            .await
            .expect("profiles")
            .into_iter()
            .find(|profile| profile.profile.media_type == MediaType::Movies)
            .expect("seeded movie quality profile")
            .id;
        let movie = storage
            .movies()
            .create(&NewMovie {
                tmdb_id: TmdbId::try_from(550_u32).expect("tmdb"),
                imdb_id: None,
                title: "The Odyssey".to_owned(),
                original_title: None,
                original_language: None,
                year: Some(2026),
                runtime_minutes: Some(173),
                overview: None,
                genres: Vec::new(),
                poster_url: None,
                backdrop_url: None,
                monitored: true,
                root_folder_id,
                quality_profile_id,
                in_cinemas_at: None,
                digital_release_at: None,
                physical_release_at: None,
                added_at: at(1),
            })
            .await
            .expect("movie");
        let path = dir.path().join("the-odyssey.mkv");
        std::fs::write(&path, b"video").expect("write fixture file");
        let file = storage
            .movie_files()
            .insert(&cider_storage::test_util::movie_file(
                movie.id,
                path.to_string_lossy().into_owned(),
                5,
                QualityTier::WebDl1080p,
                at(2),
            ))
            .await
            .expect("movie file");
        (movie.id, file.id)
    }

    // The grab that landed every file the movie holds so far.
    async fn seeded_imported_grab(storage: &Storage, movie_id: i64) {
        let grab = storage
            .grab_history()
            .insert(&NewGrab {
                release_id: RELEASE_ID.to_owned(),
                title: RELEASE_TITLE.to_owned(),
                indexer: None,
                download_client: 1,
                external_id: Some("hash".to_owned()),
                target: None,
                media_target: Some(GrabTarget {
                    kind: GrabTargetKind::Movie,
                    id: movie_id,
                }),
                by: GrabbedBy::Cider,
                status: GrabStatus::Imported,
                grabbed_at: 2,
            })
            .await
            .expect("grab");
        for file in storage
            .movie_files()
            .by_movie(movie_id)
            .await
            .expect("files")
        {
            link_file(storage, file.id, Some(grab.id)).await;
        }
    }

    async fn seeded_second_file(storage: &Storage, dir: &TempDir, movie_id: i64) -> i64 {
        let path = dir.path().join("the-odyssey-bluray.mkv");
        std::fs::write(&path, b"video").expect("write fixture file");
        storage
            .movie_files()
            .insert(&cider_storage::test_util::movie_file(
                movie_id,
                path.to_string_lossy().into_owned(),
                5,
                QualityTier::BluRay1080p,
                at(3),
            ))
            .await
            .expect("second movie file")
            .id
    }

    async fn movie_grab(
        storage: &Storage,
        movie_id: i64,
        release_id: &str,
        status: GrabStatus,
        grabbed_at: i64,
    ) -> i64 {
        storage
            .grab_history()
            .insert(&NewGrab {
                release_id: release_id.to_owned(),
                title: format!("{release_id} title"),
                indexer: None,
                download_client: 1,
                external_id: Some(format!("hash-{release_id}")),
                target: None,
                media_target: Some(GrabTarget {
                    kind: GrabTargetKind::Movie,
                    id: movie_id,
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
            FileTable::Movie,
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

    async fn listed(
        storage: &Storage,
        file_id: i64,
        blocklist_release: bool,
    ) -> AppQuery<DeleteFileParams> {
        DeleteFileParams::echoing(false, blocklist_release, &file_path(storage, file_id).await)
    }

    // Its steps end once the delete dropped the library without searching it.
    fn searching_library() -> (Arc<dyn MovieLibrary>, UnboundedReceiver<String>) {
        let (steps_tx, steps) = unbounded_channel();
        (
            Arc::new(FakeMovieLibrary::default().report_steps(steps_tx)),
            steps,
        )
    }

    async fn unmonitor(storage: &Storage, movie_id: i64) {
        storage
            .movies()
            .set_monitored(movie_id, false)
            .await
            .expect("unmonitor");
    }

    async fn is_monitored(storage: &Storage, movie_id: i64) -> bool {
        storage
            .movies()
            .by_id(movie_id)
            .await
            .expect("by_id")
            .expect("the movie")
            .movie
            .monitored
    }

    // A delete that asks for no other copy needs no library configured.
    async fn delete_movie_file(
        storage: State<Storage>,
        target: Path<(i64, i64)>,
        params: AppQuery<DeleteFileParams>,
    ) -> Result<Json<DeleteFileOutcome>, CiderError> {
        super::delete_movie_file(State(None), storage, State(EventHub::new()), target, params).await
    }

    async fn movie_file_at(storage: &Storage, movie_id: i64, path: &std::path::Path) -> i64 {
        storage
            .movie_files()
            .insert(&cider_storage::test_util::movie_file(
                movie_id,
                path.to_string_lossy().into_owned(),
                5,
                QualityTier::WebDl1080p,
                at(3),
            ))
            .await
            .expect("movie file")
            .id
    }

    fn from_disk(path: &std::path::Path) -> AppQuery<DeleteFileParams> {
        DeleteFileParams::echoing(true, false, &path.to_string_lossy())
    }

    // Every row a movie-file delete can write, read back whole so "the delete applied nothing" is one comparison.
    async fn delete_footprint(storage: &Storage, movie_id: i64) -> DeleteFootprint {
        DeleteFootprint {
            files: storage
                .movie_files()
                .by_movie(movie_id)
                .await
                .expect("movie files read back"),
            history: storage
                .movie_history()
                .by_movie(movie_id)
                .await
                .expect("movie history reads back"),
            blocklist: storage
                .blocklist()
                .list()
                .await
                .expect("blocklist reads back"),
        }
    }
}
