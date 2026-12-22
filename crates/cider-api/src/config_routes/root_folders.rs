//! `/api/root-folders` — filesystem roots a library's media lands under.
//!
//! `media_type` crosses the wire as a [`LibraryMediaView`] (`movies` / `tv` /
//! `music`); a create body naming any other value fails its decoding (a `400`).

use std::io;
use std::path;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use cider_common::api::AppJson;
use cider_common::error::CiderError;
use cider_core::{MediaType, RootFolder};
use cider_storage::repo::root_folder;
use cider_storage::{
    NewRootFolder, RootFolderDeletion, RootFolderStats, RootFolderUse, Storage, StorageError,
};
use jiff::Timestamp;
use rustix::fs::{Access, Dev};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::config_routes::time;
use crate::ws::{EventHub, HardlinkCheck, HardlinkRound, HardlinkVerdict, LibraryMediaView};

fn validate_root_folder_path(path: &str) -> Result<(), CiderError> {
    if path::Path::new(path).is_absolute() {
        return Ok(());
    }
    Err(CiderError::BadRequest(format!(
        "root folder path must be absolute, got {path:?}"
    )))
}

/// What cider can do with a library folder.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RootFolderStateView {
    /// It is a folder cider can list and write to.
    Ready,
    /// No folder is at the path, or an empty one where the library records files.
    Missing,
    /// A folder is there, but cider may not list it or write to it.
    Refused,
}

impl RootFolderStateView {
    fn refusal(self, path: &str) -> Option<String> {
        match self {
            Self::Ready => None,
            Self::Missing => Some(format!("cider can't find the folder {path}.")),
            Self::Refused => Some(format!(
                "cider can't write to {path}. Run cider as the user who owns that folder."
            )),
        }
    }
}

fn folder_access(path: &path::Path) -> RootFolderStateView {
    match std::fs::metadata(path) {
        Ok(found) if !found.is_dir() => RootFolderStateView::Missing,
        Ok(_folder)
            if std::fs::read_dir(path).is_ok()
                && rustix::fs::access(
                    path,
                    Access::READ_OK | Access::WRITE_OK | Access::EXEC_OK,
                )
                .is_ok() =>
        {
            RootFolderStateView::Ready
        }
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            RootFolderStateView::Missing
        }
        Ok(_) | Err(_) => RootFolderStateView::Refused,
    }
}

/// What cider can do with the stored root folder at `path`, for which the
/// library records `held`. Blocks on the disk.
#[must_use]
pub fn stored_state(path: &path::Path, held: RootFolderStats) -> RootFolderStateView {
    let state = folder_access(path);
    // An unmounted disk leaves its mount point behind, an empty folder.
    if state == RootFolderStateView::Ready && 0 < held.file_bytes && is_empty(path) {
        RootFolderStateView::Missing
    } else {
        state
    }
}

fn is_empty(path: &path::Path) -> bool {
    std::fs::read_dir(path).is_ok_and(|mut entries| entries.next().is_none())
}

/// Read view of a configured root folder.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct RootFolderView {
    /// Surrogate primary key.
    pub id: i64,
    /// Absolute path of the root folder.
    pub path: String,
    /// Which library this root holds.
    pub media_type: LibraryMediaView,
    /// Creation time, Unix seconds.
    pub created_at: i64,
    /// When the operator accepted that imports into it copy, Unix seconds, or
    /// `None` when not accepted.
    #[schema(required = true)]
    pub copies_accepted_at: Option<i64>,
    /// The movies, series or artists stored in it.
    pub title_count: u64,
    /// The bytes of the files recorded for those titles.
    pub size_bytes: u64,
    /// What cider can do with it, read from the disk now.
    pub state: RootFolderStateView,
    /// Bytes free on its filesystem, or `None` when cider cannot read it or
    /// `state` is not `ready`.
    #[schema(required = true)]
    pub free_bytes: Option<u64>,
    /// How imports from each enabled download client land in it, as last
    /// checked; empty until the first check.
    pub hardlink: Vec<RootFolderHardlinkView>,
    /// When the hard-link checks last ran, Unix seconds, or `None` before the
    /// first.
    #[schema(required = true)]
    pub hardlink_checked_at: Option<i64>,
}

impl RootFolderView {
    fn new(read: ReadFolder, round: &HardlinkRound) -> Self {
        let ReadFolder {
            folder,
            held,
            state,
            store,
        } = read;
        let accepted = folder.copies_accepted_at.is_some();
        Self {
            id: folder.id,
            path: folder.path,
            media_type: folder.media_type.into(),
            created_at: folder.created_at.as_second(),
            copies_accepted_at: folder.copies_accepted_at.map(Timestamp::as_second),
            title_count: held.titles,
            size_bytes: held.file_bytes,
            state,
            free_bytes: store.map(|store| store.available),
            hardlink: round
                .checks
                .iter()
                .filter(|check| check.root_folder_id == folder.id)
                .cloned()
                .map(|check| RootFolderHardlinkView::of(check, accepted))
                .collect(),
            hardlink_checked_at: round.checked_at,
        }
    }
}

/// How imports from one download client land in a root folder.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct RootFolderHardlinkView {
    /// The download client's name.
    pub client: String,
    /// Whether its imports hard-link.
    pub state: HardlinkStateView,
    /// The client's downloads folder, or `None` when the client could not say.
    #[schema(required = true)]
    pub downloads: Option<String>,
    /// Why the pair could not be tested; `None` unless `state` is `untested`.
    #[schema(required = true)]
    pub reason: Option<String>,
}

impl RootFolderHardlinkView {
    fn of(check: HardlinkCheck, accepted: bool) -> Self {
        let (state, reason) = match check.verdict {
            HardlinkVerdict::Linked => (HardlinkStateView::Linked, None),
            HardlinkVerdict::Copies if accepted => (HardlinkStateView::CopiesAccepted, None),
            HardlinkVerdict::Copies => (HardlinkStateView::Copies, None),
            HardlinkVerdict::Untested { reason } => (HardlinkStateView::Untested, Some(reason)),
        };
        Self {
            client: check.client,
            state,
            downloads: check.downloads,
            reason,
        }
    }
}

/// Whether imports from a download client into a root folder hard-link.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum HardlinkStateView {
    /// They hard-link.
    Linked,
    /// They copy, and the operator has not accepted it.
    Copies,
    /// They copy, as the operator accepted.
    CopiesAccepted,
    /// The pair could not be tested.
    Untested,
}

/// The filesystem a root folder is on.
pub(crate) struct RootStore {
    /// Its device.
    pub(crate) device: Dev,
    /// The bytes free on it for an unprivileged process.
    pub(crate) available: u64,
}

impl RootStore {
    fn of(path: &str) -> Option<Self> {
        let read = rustix::fs::stat(path)
            .and_then(|folder| Ok((folder.st_dev, rustix::fs::statvfs(path)?)))
            .inspect_err(|err| {
                tracing::warn!(error = %err, root = path, "a root folder's filesystem cannot be read");
            });
        let (device, filesystem) = read.ok()?;
        free_bytes(filesystem.f_bavail, filesystem.f_frsize, path)
            .map(|available| Self { device, available })
    }
}

fn free_bytes(available_blocks: u64, fragment_size: u64, path: &str) -> Option<u64> {
    let bytes = available_blocks.checked_mul(fragment_size);
    if bytes.is_none() {
        tracing::warn!(
            root = path,
            available_blocks,
            fragment_size,
            "a root folder's free space does not fit a u64"
        );
    }
    bytes
}

/// A stored root folder with what the library records in it and what the disk
/// says of it.
pub(crate) struct ReadFolder {
    pub(crate) folder: RootFolder,
    held: RootFolderStats,
    pub(crate) state: RootFolderStateView,
    /// `None` when `state` is not `ready` or its filesystem cannot be read.
    pub(crate) store: Option<RootStore>,
}

impl ReadFolder {
    fn read(folder: RootFolder, held: RootFolderStats) -> Self {
        let state = stored_state(path::Path::new(&folder.path), held);
        let store = match state {
            RootFolderStateView::Ready => RootStore::of(&folder.path),
            RootFolderStateView::Missing | RootFolderStateView::Refused => None,
        };
        Self {
            folder,
            held,
            state,
            store,
        }
    }
}

/// Read each of `folders` from the library and the disk, in their order.
pub(crate) async fn read_all(
    storage: &Storage,
    folders: Vec<RootFolder>,
) -> Result<Vec<ReadFolder>, CiderError> {
    let stats = storage.root_folders().stats().await?;
    on_blocking_pool(move || {
        folders
            .into_iter()
            .map(|folder| {
                let held = stats.get(&folder.id).copied().unwrap_or_default();
                ReadFolder::read(folder, held)
            })
            .collect()
    })
    .await
}

async fn view(
    storage: &Storage,
    hub: &EventHub,
    folder: RootFolder,
) -> Result<RootFolderView, CiderError> {
    let stats = storage.root_folders().stats().await?;
    let held = stats.get(&folder.id).copied().unwrap_or_default();
    let read = on_blocking_pool(move || ReadFolder::read(folder, held)).await?;
    Ok(RootFolderView::new(read, &hub.hardlink_round()))
}

// Disk reads run on the blocking pool: a hung network mount must not hold a
// runtime worker.
async fn on_blocking_pool<T: Send + 'static>(
    read: impl FnOnce() -> T + Send + 'static,
) -> Result<T, CiderError> {
    tokio::task::spawn_blocking(read).await.map_err(|err| {
        tracing::error!(error = %err, "root folders: a read of the disk did not complete");
        CiderError::Internal("a read of the root folders' disk did not complete".to_owned())
    })
}

/// Create body for a root folder.
#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateRootFolderRequest {
    /// Absolute path of the root folder.
    pub path: String,
    /// Which library this root holds.
    pub media_type: LibraryMediaView,
}

/// `GET /api/root-folders` — list every root folder.
#[utoipa::path(
    get,
    path = "/api/root-folders",
    tag = "root-folders",
    responses((status = 200, description = "Root folders", body = [RootFolderView])),
    security(("api_key" = []))
)]
pub async fn list_root_folders(
    State(storage): State<Storage>,
    State(hub): State<EventHub>,
) -> Result<Json<Vec<RootFolderView>>, CiderError> {
    let folders = storage.root_folders().list().await?;
    let round = hub.hardlink_round();
    let views = read_all(&storage, folders)
        .await?
        .into_iter()
        .map(|read| RootFolderView::new(read, &round))
        .collect();
    Ok(Json(views))
}

/// `GET /api/root-folders/{id}` — fetch one root folder.
#[utoipa::path(
    get,
    path = "/api/root-folders/{id}",
    tag = "root-folders",
    params(("id" = i64, Path, description = "Root folder id")),
    responses(
        (status = 200, description = "Root folder", body = RootFolderView),
        (status = 404, description = "No such root folder")
    ),
    security(("api_key" = []))
)]
pub async fn get_root_folder(
    State(storage): State<Storage>,
    State(hub): State<EventHub>,
    Path(id): Path<i64>,
) -> Result<Json<RootFolderView>, CiderError> {
    let folder = storage
        .root_folders()
        .by_id(id)
        .await?
        .ok_or(CiderError::NotFound)?;
    Ok(Json(view(&storage, &hub, folder).await?))
}

/// `POST /api/root-folders` — register a root folder cider can list and write
/// to.
#[utoipa::path(
    post,
    path = "/api/root-folders",
    tag = "root-folders",
    request_body = CreateRootFolderRequest,
    responses(
        (status = 201, description = "Created root folder", body = RootFolderView),
        (status = 400, description = "Non-absolute path, unknown media_type, or a folder that is not there or that cider cannot write to; the message says which"),
        (status = 409, description = "The folder is already added; the message names its library")
    ),
    security(("api_key" = []))
)]
pub async fn create_root_folder(
    State(storage): State<Storage>,
    State(hub): State<EventHub>,
    body: AppJson<CreateRootFolderRequest>,
) -> Result<(StatusCode, Json<RootFolderView>), CiderError> {
    let request = body.into_inner();
    validate_root_folder_path(&request.path)?;
    let path = root_folder::normalise_path(&request.path);
    let probed = path.clone();
    let state = on_blocking_pool(move || folder_access(path::Path::new(&probed))).await?;
    if let Some(refusal) = state.refusal(&path) {
        return Err(CiderError::BadRequest(refusal));
    }
    let new = NewRootFolder {
        path,
        media_type: request.media_type.into(),
        created_at: time::now_whole_second(),
    };
    let folder = match storage.root_folders().create(&new).await {
        Ok(folder) => folder,
        Err(err @ StorageError::AlreadyExists(_)) => {
            let stored = storage.root_folders().list().await?;
            return Err(stored
                .iter()
                .find(|folder| folder.path == new.path)
                .map_or_else(|| err.into(), already_added));
        }
        Err(err) => return Err(err.into()),
    };
    hub.request_hardlink_probe();
    Ok((
        StatusCode::CREATED,
        Json(view(&storage, &hub, folder).await?),
    ))
}

/// `POST /api/root-folders/{id}/accept-copies` — accept that imports into a
/// root folder copy instead of hard-linking, so Home stops listing it. An
/// earlier acceptance keeps its time.
#[utoipa::path(
    post,
    path = "/api/root-folders/{id}/accept-copies",
    tag = "root-folders",
    params(("id" = i64, Path, description = "Root folder id")),
    responses(
        (status = 200, description = "The root folder with its copies accepted", body = RootFolderView),
        (status = 404, description = "No such root folder")
    ),
    security(("api_key" = []))
)]
pub async fn accept_copies(
    State(storage): State<Storage>,
    State(hub): State<EventHub>,
    Path(id): Path<i64>,
) -> Result<Json<RootFolderView>, CiderError> {
    let folder = storage
        .root_folders()
        .accept_copies(id, Timestamp::now())
        .await?
        .ok_or(CiderError::NotFound)?;
    Ok(Json(view(&storage, &hub, folder).await?))
}

/// `DELETE /api/root-folders/{id}` — delete a root folder no title uses.
///
/// A root folder titles still use is kept, answering `409` with a sentence
/// naming how many.
#[utoipa::path(
    delete,
    path = "/api/root-folders/{id}",
    tag = "root-folders",
    params(("id" = i64, Path, description = "Root folder id")),
    responses(
        (status = 204, description = "Deleted"),
        (status = 404, description = "No such root folder"),
        (status = 409, description = "Titles still use the root folder; the message names how many")
    ),
    security(("api_key" = []))
)]
pub async fn delete_root_folder(
    State(storage): State<Storage>,
    State(hub): State<EventHub>,
    Path(id): Path<i64>,
) -> Result<StatusCode, CiderError> {
    let folder = storage
        .root_folders()
        .by_id(id)
        .await?
        .ok_or(CiderError::NotFound)?;
    match storage.root_folders().delete_unused(id).await? {
        RootFolderDeletion::Deleted => {
            hub.request_hardlink_probe();
            Ok(StatusCode::NO_CONTENT)
        }
        RootFolderDeletion::InUse(usage) => {
            Err(CiderError::Conflict(in_use_message(&folder.path, usage)))
        }
    }
}

fn already_added(stored: &RootFolder) -> CiderError {
    let library = match stored.media_type {
        MediaType::Movies => "Movies",
        MediaType::Tv => "Series",
        MediaType::Music => "Music",
    };
    CiderError::Conflict(format!("{} is already added for {library}.", stored.path))
}

// Names only the kinds that use the root, as the root-folder screen words it.
fn in_use_message(path: &str, usage: RootFolderUse) -> String {
    let counted = |count: i64, one: &str, many: &str| {
        (count > 0).then(|| format!("{count} {}", if count == 1 { one } else { many }))
    };
    let parts: Vec<String> = [
        counted(usage.movies, "movie", "movies"),
        counted(usage.series, "series", "series"),
        counted(usage.artists, "artist", "artists"),
    ]
    .into_iter()
    .flatten()
    .collect();
    let titles = match parts.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => parts.concat(),
    };
    let verb = if usage.movies + usage.series + usage.artists == 1 {
        "is"
    } else {
        "are"
    };
    format!(
        "{titles} {verb} stored in {path}. Move them to another root folder or delete them first."
    )
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use std::os::unix::fs::PermissionsExt as _;

    use axum::Json;
    use axum::extract::{Path, State};
    use cider_common::api::AppJson;
    use cider_common::error::CiderError;
    use cider_storage::test_util::{TestStorage, storage};
    use cider_storage::{RootFolderStats, RootFolderUse};
    use tempfile::TempDir;

    use crate::config_routes::hardlink_check_requested;
    use crate::ws::{EventHub, LibraryMediaView};

    use super::{
        CreateRootFolderRequest, RootFolderStateView, create_root_folder, delete_root_folder,
        folder_access, free_bytes, in_use_message, stored_state, validate_root_folder_path,
    };

    #[test]
    fn a_folder_is_ready_and_a_file_or_nothing_at_the_path_is_missing() {
        let dir = TempDir::new().expect("tempdir");
        let file = dir.path().join("Heat.mkv");
        std::fs::write(&file, b"bytes").expect("write");

        assert_eq!(
            [
                RootFolderStateView::Ready,
                RootFolderStateView::Missing,
                RootFolderStateView::Missing,
                RootFolderStateView::Missing,
            ],
            [
                folder_access(dir.path()),
                folder_access(&file),
                folder_access(&file.join("below")),
                folder_access(&dir.path().join("nothing")),
            ],
        );
    }

    #[test]
    fn a_folder_is_refused_when_a_write_into_it_would_be() {
        let dir = TempDir::new().expect("tempdir");
        let locked = dir.path().join("locked");
        std::fs::create_dir(&locked).expect("mkdir");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555))
            .expect("make it read-only");
        let state = folder_access(&locked);
        // Root writes there whatever the mode says.
        let expected = if std::fs::write(locked.join("probe"), b"").is_ok() {
            RootFolderStateView::Ready
        } else {
            RootFolderStateView::Refused
        };

        assert_eq!(expected, state);
    }

    #[test]
    fn an_empty_folder_is_missing_only_while_the_library_records_files_in_it() {
        let dir = TempDir::new().expect("tempdir");
        let held = RootFolderStats {
            titles: 1,
            file_bytes: 1,
        };
        let empty = (
            stored_state(dir.path(), held),
            stored_state(dir.path(), RootFolderStats::default()),
        );
        std::fs::create_dir(dir.path().join("Heat (1995)")).expect("mkdir");

        assert_eq!(
            (
                (RootFolderStateView::Missing, RootFolderStateView::Ready),
                RootFolderStateView::Ready,
            ),
            (empty, stored_state(dir.path(), held)),
        );
    }

    #[test]
    fn free_space_past_u64_reads_like_a_failed_stat() {
        assert_eq!(
            (Some(8_192), None),
            (
                free_bytes(2, 4_096, "/data/movies"),
                free_bytes(u64::MAX, 4_096, "/data/movies"),
            ),
            "blocks times the fragment size, and no figure once that overflows",
        );
    }

    #[tokio::test]
    async fn each_root_folder_write_asks_for_the_hardlink_check_again() {
        let TestStorage { storage, dir } = storage().await;
        let hub = EventHub::new();

        let (_status, Json(created)) = create_root_folder(
            State(storage.clone()),
            State(hub.clone()),
            AppJson::new(CreateRootFolderRequest {
                path: dir.path().to_string_lossy().into_owned(),
                media_type: LibraryMediaView::Movies,
            }),
        )
        .await
        .expect("create");
        let after_create = hardlink_check_requested(&hub);
        delete_root_folder(State(storage.clone()), State(hub.clone()), Path(created.id))
            .await
            .expect("delete");
        let after_delete = hardlink_check_requested(&hub);
        let refused =
            delete_root_folder(State(storage.clone()), State(hub.clone()), Path(created.id)).await;
        let after_refused = hardlink_check_requested(&hub);

        assert_eq!(
            (true, true, true, false),
            (
                after_create,
                after_delete,
                matches!(refused, Err(CiderError::NotFound)),
                after_refused,
            ),
            "a create and a delete each ask for the hard-link check again; a delete of a \
             root that is gone does not",
        );
        storage.close().await;
    }

    #[test]
    fn an_in_use_refusal_names_only_the_kinds_that_use_the_root() {
        let usage = |movies, series, artists| RootFolderUse {
            movies,
            series,
            artists,
        };
        assert_eq!(
            [
                "2 movies are stored in /lib. Move them to another root folder or delete them \
                 first.",
                "1 series is stored in /lib. Move them to another root folder or delete them \
                 first.",
                "1 movie, 44 series and 3 artists are stored in /lib. Move them to another root \
                 folder or delete them first.",
            ],
            [
                in_use_message("/lib", usage(2, 0, 0)),
                in_use_message("/lib", usage(0, 1, 0)),
                in_use_message("/lib", usage(1, 44, 3)),
            ],
        );
    }

    #[test]
    fn absolute_path_is_accepted() {
        assert!(validate_root_folder_path("/movies").is_ok());
    }

    #[test]
    fn relative_path_is_rejected() {
        // "not-an-absolute-path" persisted silently and broke imports.
        let err = validate_root_folder_path("not-an-absolute-path")
            .expect_err("a relative path must be rejected");
        assert!(
            err.to_string().contains("must be absolute"),
            "the error names the absolute-path requirement, got: {err}",
        );
    }

    #[test]
    fn empty_path_is_rejected() {
        assert!(validate_root_folder_path("").is_err());
    }

    #[test]
    fn dot_relative_path_is_rejected() {
        assert!(validate_root_folder_path("./media").is_err());
    }
}
