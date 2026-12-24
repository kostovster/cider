//! `/api/fs/browse` — the directory picker for the root-folder add flow.
//!
//! A read-only listing of immediate sub-directories, confined to the browse
//! roots saved in Settings, or with none saved to the top folders cider can see
//! but the system's. cider's own data folder is left out, however it is reached;
//! a folder inside it that is mounted elsewhere by itself is not recognised.

use std::path::{Component, Path, PathBuf};

use axum::Json;
use axum::extract::State;
use axum::routing::get;
use cider_common::api::AppQuery;
use cider_common::error::CiderError;
use cider_import::fs::FileIdentity;
use cider_storage::Storage;
use serde::{Deserialize, Serialize};

use crate::config_routes::browse_settings;
use crate::folder;
use crate::operator_routes::OperatorRoutes;

const ROUTE_FS_BROWSE: &str = "/api/fs/browse";

const TOP_FOLDER: &str = "/";

// The folders of `/` a Linux system keeps for itself, a Debian one's among them.
const SYSTEM_FOLDERS: [&str; 24] = [
    "bin",
    "bin.usr-is-merged",
    "boot",
    "cdrom",
    "dev",
    "etc",
    "home",
    "lib",
    "lib.usr-is-merged",
    "lib32",
    "lib64",
    "libx32",
    "lost+found",
    "opt",
    "proc",
    "root",
    "run",
    "sbin",
    "sbin.usr-is-merged",
    "snap",
    "sys",
    "tmp",
    "usr",
    "var",
];

/// Query parameters for [`browse`].
#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct BrowseParams {
    /// Absolute directory to list. Absent, empty, or exactly `/` returns the
    /// folders the picker is confined to as the top-level entries: the saved
    /// browse roots, or with none saved the top folders cider can see but the
    /// system's. cider's own data folder and all below it is left out, however
    /// it is reached, but not a folder inside it mounted elsewhere by itself.
    #[serde(default)]
    pub path: Option<String>,
}

/// One directory entry in a browse listing.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct DirEntryView {
    /// Display name (the final path component).
    pub name: String,
    /// Absolute path of the entry.
    pub path: String,
}

// Kept distinct from [`CiderError`] so the pure resolver stays framework-agnostic and unit-testable.
#[derive(Debug, PartialEq, Eq)]
enum BrowseReject {
    // The path resolved outside every folder the picker lists, or into cider's own. → 403.
    Forbidden,
    // The path is lexically inside a root but does not exist on disk. → 404.
    NotFound,
    // The path is lexically inside a root, but cider may not enter or list it. → 400.
    NoAccess,
    // The path exists inside a root but is a file, not a directory. → 400.
    NotADirectory,
}

impl From<BrowseReject> for CiderError {
    fn from(reject: BrowseReject) -> Self {
        match reject {
            BrowseReject::Forbidden => Self::Forbidden,
            BrowseReject::NotFound => Self::NotFound,
            BrowseReject::NoAccess => Self::BadRequest(
                "cider has no access to this folder. Run cider as the user who owns it.".to_owned(),
            ),
            BrowseReject::NotADirectory => Self::BadRequest("path is not a directory".to_owned()),
        }
    }
}

pub(crate) fn operator_routes() -> OperatorRoutes {
    OperatorRoutes::default().route(ROUTE_FS_BROWSE, get(browse))
}

/// `GET /api/fs/browse` — list the immediate sub-directories of a path.
#[utoipa::path(
    get,
    path = "/api/fs/browse",
    tag = "fs",
    params(BrowseParams),
    responses(
        (status = 200, description = "Immediate sub-directory entries", body = [DirEntryView]),
        (status = 400, description = "Path is a file, or a folder cider may not open"),
        (status = 403, description = "Path is outside every folder the picker lists, or in cider's own data folder"),
        (status = 404, description = "Path inside a root does not exist")
    ),
    security(("api_key" = []))
)]
pub async fn browse(
    State(storage): State<Storage>,
    params: AppQuery<BrowseParams>,
) -> Result<Json<Vec<DirEntryView>>, CiderError> {
    let params = params.into_inner();
    let saved = browse_settings::stored_roots(&storage).await?;
    let data_dir = storage.data_dir().to_path_buf();
    let requested = PathBuf::from(params.path.as_deref().map(str::trim).unwrap_or_default());
    let context = requested.clone();
    // canonicalize + read_dir block the worker thread for the whole call — a
    // browse into a slow or unmounted mount would park an async request until it
    // returns. Run the confinement check and the listing together on the blocking
    // pool in one hop.
    let listing = browse_blocking(context, move || {
        let top = Path::new(TOP_FOLDER);
        let own = OwnFolder::at(&data_dir)?;
        let roots = picker_roots(saved, top, &own)?;
        if requested.as_os_str().is_empty() || requested == top {
            Ok(roots_listing(&roots))
        } else {
            let dir = resolve_within_roots(&requested, &roots, &own)?;
            list_subdirectories(&dir, &own)
        }
    })
    .await?;
    Ok(Json(listing))
}

// cider's data folder, which the picker neither lists nor opens, nor anything below it. Told by the folder it is, since a second mount shows it under another path; a mount of only a folder inside it is not recognised.
struct OwnFolder(FileIdentity);

impl OwnFolder {
    fn at(data_dir: &Path) -> Result<Self, CiderError> {
        folder::identity(data_dir)
            .map(Self)
            .ok_or_else(|| CiderError::Internal("cider's data folder cannot be read".to_owned()))
    }

    fn is(&self, path: &Path) -> bool {
        folder::identity(path).is_some_and(|found| found.same_inode(self.0))
    }

    // A path that is not there is judged by the nearest folder above it that is.
    fn holds(&self, path: &Path) -> bool {
        path.ancestors()
            .find_map(|above| std::fs::canonicalize(above).ok())
            .is_some_and(|canonical| canonical.ancestors().any(|above| self.is(above)))
    }
}

fn picker_roots(
    saved: Vec<PathBuf>,
    top: &Path,
    own: &OwnFolder,
) -> Result<Vec<PathBuf>, CiderError> {
    if saved.is_empty() {
        Ok(list_subdirectories(top, own)?
            .into_iter()
            .filter(|entry| !SYSTEM_FOLDERS.contains(&entry.name.as_str()))
            .map(|entry| PathBuf::from(entry.path))
            .collect())
    } else {
        Ok(saved.into_iter().filter(|root| !own.holds(root)).collect())
    }
}

// A `spawn_blocking` closure inherits neither the caller's tracing span nor its subscriber, so both are carried across.
async fn browse_blocking<T, F>(context: PathBuf, work: F) -> Result<T, CiderError>
where
    F: FnOnce() -> Result<T, CiderError> + Send + 'static,
    T: Send + 'static,
{
    let span = tracing::Span::current();
    let dispatch = tracing::dispatcher::get_default(tracing::Dispatch::clone);
    tokio::task::spawn_blocking(move || {
        tracing::dispatcher::with_default(&dispatch, || span.in_scope(work))
    })
    .await
    .unwrap_or_else(|err| {
        tracing::error!(
            path = %context.display(),
            error = %err,
            "a blocking directory listing did not complete; abandoning the browse",
        );
        Err(CiderError::Internal(
            "directory listing did not complete".to_owned(),
        ))
    })
}

fn roots_listing(roots: &[PathBuf]) -> Vec<DirEntryView> {
    roots.iter().map(|root| entry_view(root)).collect()
}

fn entry_view(path: &Path) -> DirEntryView {
    let name = path.file_name().map_or_else(
        || path.to_string_lossy().into_owned(),
        |name| name.to_string_lossy().into_owned(),
    );
    DirEntryView {
        name,
        path: path.to_string_lossy().into_owned(),
    }
}

// Stage 1 (lexical): the lexically-normalised path must be under a root, else [`BrowseReject::Forbidden`] — no filesystem access happens first.
// Stage 2 (canonical): the path is canonicalised and its real form must `starts_with` a canonicalised root, else `Forbidden`: a symlink inside a root that points outside every root is caught here, after the lexical precheck has already passed.
// A path in cider's own folder is `Forbidden` before anything is told of it, whether it exists included.
fn resolve_within_roots(
    requested: &Path,
    roots: &[PathBuf],
    own: &OwnFolder,
) -> Result<PathBuf, BrowseReject> {
    let lexical = lexically_normalise(requested);
    if !roots.iter().any(|root| lexical.starts_with(root)) || own.holds(&lexical) {
        return Err(BrowseReject::Forbidden);
    }
    let canonical = match std::fs::canonicalize(&lexical) {
        Ok(canonical) => canonical,
        // Any other failure fails closed.
        Err(err) => return Err(unopened(&err).unwrap_or(BrowseReject::Forbidden)),
    };
    let within_canonical_root = roots
        .iter()
        .filter_map(|root| canonicalise_root(root))
        .any(|root| canonical.starts_with(&root));
    if !within_canonical_root {
        return Err(BrowseReject::Forbidden);
    }
    if !canonical.is_dir() {
        return Err(BrowseReject::NotADirectory);
    }
    Ok(canonical)
}

fn unopened(error: &std::io::Error) -> Option<BrowseReject> {
    match error.kind() {
        std::io::ErrorKind::NotFound => Some(BrowseReject::NotFound),
        std::io::ErrorKind::PermissionDenied => Some(BrowseReject::NoAccess),
        _ => None,
    }
}

// A configured root that does not exist or is not canonicalisable is dropped from the comparison set — which fails closed (fewer paths pass).
fn canonicalise_root(root: &Path) -> Option<PathBuf> {
    match std::fs::canonicalize(root) {
        Ok(canonical) => Some(canonical),
        Err(err) => {
            tracing::warn!(
                root = %root.display(),
                error = %err,
                "configured browse root cannot be canonicalised; skipping it",
            );
            None
        }
    }
}

// This is the cheap escape rejection — the authoritative symlink-aware check is the canonicalisation in [`resolve_within_roots`].
fn lexically_normalise(path: &Path) -> PathBuf {
    let mut normalised = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                normalised.pop();
            }
            Component::CurDir => {}
            other => normalised.push(other.as_os_str()),
        }
    }
    normalised
}

// `dir` is already confirmed to be a directory inside a root and outside cider's own folder.
fn list_subdirectories(dir: &Path, own: &OwnFolder) -> Result<Vec<DirEntryView>, CiderError> {
    let entries = std::fs::read_dir(dir).map_err(|err| {
        unopened(&err).map_or_else(|| CiderError::Internal(err.to_string()), CiderError::from)
    })?;
    let mut listing: Vec<DirEntryView> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|file_type| file_type.is_dir()))
        .filter(|entry| !is_dotfile(&entry.file_name()))
        .map(|entry| entry.path())
        .filter(|path| !own.is(path))
        .map(|path| entry_view(&path))
        .collect();
    listing.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(listing)
}

fn is_dotfile(name: &std::ffi::OsStr) -> bool {
    name.to_string_lossy().starts_with('.')
}

#[cfg(test)]
mod test;
