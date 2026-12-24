//! `/api/root-folders` — filesystem roots a library's media lands under.
//!
//! `media_type` crosses the wire as a [`LibraryMediaView`] (`movies` / `tv` /
//! `music`); a create body naming any other value fails its decoding (a `400`).

use std::path;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use cider_common::api::AppJson;
use cider_common::error::CiderError;
use cider_core::{MediaType, RootFolder};
use cider_storage::repo::root_folder;
use cider_storage::{NewRootFolder, RootFolderDeletion, RootFolderStats, RootFolderUse, Storage};
use jiff::Timestamp;
use rustix::fs::Dev;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::config_routes::time;
use crate::folder::{self, FolderAccess, FolderJudge};
use crate::hardlinks::{HardlinkCheck, HardlinkRound, HardlinkVerdict, Hardlinks};
use crate::library_media::LibraryMediaView;
use crate::operator_routes::OperatorRoutes;
use crate::ws::EventHub;

const ROUTE_ROOT_FOLDERS: &str = "/api/root-folders";
const ROUTE_ROOT_FOLDER_BY_ID: &str = "/api/root-folders/{id}";
const ROUTE_ROOT_FOLDER_ACCEPT_COPIES: &str = "/api/root-folders/{id}/accept-copies";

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
    /// A folder is there, but cider may not list it, enter it or write to it.
    Refused,
}

impl From<FolderAccess> for RootFolderStateView {
    fn from(access: FolderAccess) -> Self {
        match access {
            FolderAccess::Ready => Self::Ready,
            FolderAccess::Missing => Self::Missing,
            FolderAccess::ReadOnly | FolderAccess::Closed => Self::Refused,
        }
    }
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

fn may_be_added(judge: &FolderJudge, path: &str, stored: &[RootFolder]) -> Result<(), CiderError> {
    let folder = path::Path::new(path);
    let state = RootFolderStateView::from(judge.judge(folder, false));
    let same = folder::identity(folder).and_then(|added| {
        stored.iter().find(|root| {
            folder::identity(path::Path::new(&root.path))
                .is_some_and(|known| known.same_inode(added))
        })
    });
    match (state.refusal(path), same) {
        (Some(refusal), _) => Err(CiderError::BadRequest(refusal)),
        (None, Some(root)) => Err(already_added(root)),
        (None, None) => Ok(()),
    }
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
    fn read(judge: &FolderJudge, folder: RootFolder, held: RootFolderStats) -> Self {
        let access = judge.judge(path::Path::new(&folder.path), 0 < held.file_bytes);
        let state = RootFolderStateView::from(access);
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

/// Read every root folder from the library and the disk, in root-folder order.
pub(crate) async fn read_all(
    storage: &Storage,
    hub: &EventHub,
) -> Result<Vec<ReadFolder>, CiderError> {
    let folders = storage.root_folders().list().await?;
    let stats = storage.root_folders().stats().await?;
    let judge = hub.folders().clone();
    on_blocking_pool(move || {
        folders
            .into_iter()
            .map(|folder| {
                let held = stats.get(&folder.id).copied().unwrap_or_default();
                ReadFolder::read(&judge, folder, held)
            })
            .collect()
    })
    .await
}

async fn view(
    storage: &Storage,
    hub: &EventHub,
    hardlinks: &Hardlinks,
    folder: RootFolder,
) -> Result<RootFolderView, CiderError> {
    let stats = storage.root_folders().stats().await?;
    let held = stats.get(&folder.id).copied().unwrap_or_default();
    let judge = hub.folders().clone();
    let read = on_blocking_pool(move || ReadFolder::read(&judge, folder, held)).await?;
    Ok(RootFolderView::new(read, &hardlinks.round()))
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

pub(super) fn operator_routes() -> OperatorRoutes {
    OperatorRoutes::default()
        .route(
            ROUTE_ROOT_FOLDERS,
            get(list_root_folders).post(create_root_folder),
        )
        .route(
            ROUTE_ROOT_FOLDER_BY_ID,
            get(get_root_folder).delete(delete_root_folder),
        )
        .route(ROUTE_ROOT_FOLDER_ACCEPT_COPIES, post(accept_copies))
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
    State(hardlinks): State<Hardlinks>,
) -> Result<Json<Vec<RootFolderView>>, CiderError> {
    let round = hardlinks.round();
    let views = read_all(&storage, &hub)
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
    State(hardlinks): State<Hardlinks>,
    Path(id): Path<i64>,
) -> Result<Json<RootFolderView>, CiderError> {
    let folder = storage
        .root_folders()
        .by_id(id)
        .await?
        .ok_or(CiderError::NotFound)?;
    Ok(Json(view(&storage, &hub, &hardlinks, folder).await?))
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
        (status = 409, description = "The folder is already added, by this path or another that leads to it; the message names the stored one and its library")
    ),
    security(("api_key" = []))
)]
pub async fn create_root_folder(
    State(storage): State<Storage>,
    State(hub): State<EventHub>,
    State(hardlinks): State<Hardlinks>,
    body: AppJson<CreateRootFolderRequest>,
) -> Result<(StatusCode, Json<RootFolderView>), CiderError> {
    let request = body.into_inner();
    validate_root_folder_path(&request.path)?;
    let path = root_folder::normalise_path(&request.path);
    let stored = storage.root_folders().list().await?;
    let (judge, added) = (hub.folders().clone(), path.clone());
    on_blocking_pool(move || may_be_added(&judge, &added, &stored)).await??;
    let folder = storage
        .root_folders()
        .create(&NewRootFolder {
            path,
            media_type: request.media_type.into(),
            created_at: time::now_whole_second(),
        })
        .await?;
    hardlinks.request_check();
    Ok((
        StatusCode::CREATED,
        Json(view(&storage, &hub, &hardlinks, folder).await?),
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
    State(hardlinks): State<Hardlinks>,
    Path(id): Path<i64>,
) -> Result<Json<RootFolderView>, CiderError> {
    let folder = storage
        .root_folders()
        .accept_copies(id, Timestamp::now())
        .await?
        .ok_or(CiderError::NotFound)?;
    Ok(Json(view(&storage, &hub, &hardlinks, folder).await?))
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
    State(hardlinks): State<Hardlinks>,
    Path(id): Path<i64>,
) -> Result<StatusCode, CiderError> {
    let folder = storage
        .root_folders()
        .by_id(id)
        .await?
        .ok_or(CiderError::NotFound)?;
    match storage.root_folders().delete_unused(id).await? {
        RootFolderDeletion::Deleted => {
            hardlinks.request_check();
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
    use std::os::unix::fs::PermissionsExt as _;

    use axum::Json;
    use axum::extract::{Path, State};
    use cider_common::api::AppJson;
    use cider_common::error::CiderError;
    use cider_storage::RootFolderUse;
    use cider_storage::test_util::{TestStorage, storage};
    use cider_test_support::as_plain_user;
    use tempfile::TempDir;

    use crate::config_routes::hardlink_check_requested;
    use crate::hardlinks::Hardlinks;
    use crate::library_media::LibraryMediaView;
    use crate::ws::EventHub;

    use super::{
        CreateRootFolderRequest, create_root_folder, delete_root_folder, free_bytes,
        in_use_message, validate_root_folder_path,
    };

    #[tokio::test]
    async fn a_folder_already_added_is_refused_however_its_path_leads_there() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let library = TempDir::new().expect("tempdir");
        let movies = library.path().join("movies");
        std::fs::create_dir(&movies).expect("mkdir");
        std::os::unix::fs::symlink(&movies, library.path().join("films")).expect("symlink");
        let base = library.path().to_string_lossy().into_owned();
        let add = |path: String| {
            create_root_folder(
                State(storage.clone()),
                State(EventHub::new()),
                State(Hardlinks::default()),
                AppJson::new(CreateRootFolderRequest {
                    path,
                    media_type: LibraryMediaView::Movies,
                }),
            )
        };
        let (_status, _added) = add(format!("{base}/movies")).await.expect("the first add");

        let mut answers = Vec::new();
        for spelled in [
            "movies",
            "/movies",
            "./movies",
            "movies/.",
            "movies/../movies",
            "films",
        ] {
            answers.push(match add(format!("{base}/{spelled}")).await {
                Err(CiderError::Conflict(message)) => message,
                other => format!("{other:?}"),
            });
        }

        assert_eq!(
            (
                vec![format!("{base}/movies is already added for Movies."); 6],
                1
            ),
            (
                answers,
                storage.root_folders().list().await.expect("list").len(),
            ),
        );
    }

    #[test]
    fn a_folder_cider_may_not_write_to_is_refused_and_stores_nothing() {
        let (answer, stored) = as_plain_user(|| async {
            let TestStorage { storage, dir: _dir } = storage().await;
            let library = TempDir::new().expect("tempdir");
            std::fs::set_permissions(library.path(), std::fs::Permissions::from_mode(0o555))
                .expect("another user's folder");
            let answer = create_root_folder(
                State(storage.clone()),
                State(EventHub::new()),
                State(Hardlinks::default()),
                AppJson::new(CreateRootFolderRequest {
                    path: library.path().to_string_lossy().into_owned(),
                    media_type: LibraryMediaView::Movies,
                }),
            )
            .await;
            (
                matches!(answer, Err(CiderError::BadRequest(message)) if message.contains("can't write")),
                storage.root_folders().list().await.expect("list").len(),
            )
        });

        assert_eq!((true, 0), (answer, stored));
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
        let hardlinks = Hardlinks::default();

        let (_status, Json(created)) = create_root_folder(
            State(storage.clone()),
            State(EventHub::new()),
            State(hardlinks.clone()),
            AppJson::new(CreateRootFolderRequest {
                path: dir.path().to_string_lossy().into_owned(),
                media_type: LibraryMediaView::Movies,
            }),
        )
        .await
        .expect("create");
        let delete = || {
            delete_root_folder(
                State(storage.clone()),
                State(hardlinks.clone()),
                Path(created.id),
            )
        };
        let after_create = hardlink_check_requested(&hardlinks);
        delete().await.expect("delete");
        let after_delete = hardlink_check_requested(&hardlinks);
        let refused = delete().await;
        let after_refused = hardlink_check_requested(&hardlinks);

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
