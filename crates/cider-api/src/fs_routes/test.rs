#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use axum::Json;
use axum::extract::State;
use cider_test_support::as_plain_user;
use tempfile::TempDir;

use cider_common::api::AppQuery;
use cider_common::error::CiderError;
use cider_storage::test_util::{TestStorage, seed_at, storage};

use cider_storage::{BrowseSettingsUpdate, Storage};

use super::{
    BrowseParams, BrowseReject, DirEntryView, OwnFolder, browse, browse_blocking,
    lexically_normalise, list_subdirectories, picker_roots, resolve_within_roots, roots_listing,
};

async fn save_roots(storage: &Storage, roots: &[PathBuf]) {
    storage
        .browse_settings()
        .put(
            &BrowseSettingsUpdate {
                roots: roots
                    .iter()
                    .map(|root| root.to_string_lossy().into_owned())
                    .collect(),
            },
            1,
        )
        .await
        .expect("the browse roots are saved");
}

fn roots(paths: &[&Path]) -> Vec<PathBuf> {
    paths.iter().map(|p| p.to_path_buf()).collect()
}

#[test]
fn lexical_normalise_resolves_dot_and_parent() {
    assert_eq!(
        PathBuf::from("/a/c"),
        lexically_normalise(Path::new("/a/b/../c")),
    );
    assert_eq!(
        PathBuf::from("/a/b"),
        lexically_normalise(Path::new("/a/./b")),
    );
}

#[test]
fn lexical_normalise_cannot_escape_above_its_root() {
    // Excess `..` are dropped — the textual normalisation never yields a
    // path above the filesystem root.
    assert_eq!(
        PathBuf::from("/etc"),
        lexically_normalise(Path::new("/a/../../etc")),
    );
}

#[test]
fn resolve_rejects_path_outside_roots_as_forbidden() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path().join("root");
    std::fs::create_dir_all(&root).expect("mkdir");
    let err = resolve(Path::new("/etc"), &roots(&[&root])).expect_err("/etc is outside the root");
    assert_eq!(BrowseReject::Forbidden, err);
}

#[test]
fn resolve_rejects_parent_traversal_escape_as_forbidden() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path().join("root");
    std::fs::create_dir_all(&root).expect("mkdir");
    // `<root>/../` lexically normalises to the temp dir, which is not under
    // the root — rejected at the lexical stage, before any fs access.
    let escape = root.join("..");
    let err = resolve(&escape, &roots(&[&root])).expect_err("parent traversal escapes the root");
    assert_eq!(BrowseReject::Forbidden, err);
}

#[test]
fn resolve_rejects_symlink_pointing_outside_root() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path().join("root");
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(&root).expect("mkdir root");
    std::fs::create_dir_all(&outside).expect("mkdir outside");
    let link = root.join("escape");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, &link).expect("symlink");
    // Lexically `<root>/escape` is inside the root (stage 1 passes), but its
    // canonical target is `outside`, outside every root — stage 2 rejects.
    let err = resolve(&link, &roots(&[&root])).expect_err("symlink out of root must be forbidden");
    assert_eq!(BrowseReject::Forbidden, err);
}

#[test]
fn resolve_reports_missing_path_inside_root_as_not_found() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path().join("root");
    std::fs::create_dir_all(&root).expect("mkdir");
    let missing = root.join("does-not-exist");
    let err = resolve(&missing, &roots(&[&root])).expect_err("missing path inside a root is 404");
    assert_eq!(BrowseReject::NotFound, err);
}

#[test]
fn resolve_reports_a_file_as_not_a_directory() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path().join("root");
    std::fs::create_dir_all(&root).expect("mkdir");
    let file = root.join("movie.mkv");
    std::fs::write(&file, b"bytes").expect("write");
    let err = resolve(&file, &roots(&[&root])).expect_err("a file is not browsable");
    assert_eq!(BrowseReject::NotADirectory, err);
}

#[test]
fn resolve_accepts_a_directory_inside_a_root() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path().join("root");
    let child = root.join("Movies");
    std::fs::create_dir_all(&child).expect("mkdir child");
    let resolved = resolve(&child, &roots(&[&root])).expect("a real child dir resolves");
    assert_eq!(
        std::fs::canonicalize(&child).expect("canon"),
        resolved,
        "resolves to the canonical child path",
    );
}

#[tokio::test]
async fn browse_treats_root_slash_as_the_roots_listing() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let media = TempDir::new().expect("tempdir");
    let root = media.path().join("root");
    std::fs::create_dir_all(&root).expect("mkdir");
    save_roots(&storage, std::slice::from_ref(&root)).await;
    let params = BrowseParams {
        path: Some("/".to_owned()),
    };
    let Json(listing) = browse(State(storage), AppQuery::new(params))
        .await
        .expect("`/` is an alias for the roots listing, not a forbidden path");
    assert_eq!(roots_listing(&[root]), listing);
}

#[tokio::test]
async fn browse_still_forbids_a_path_outside_every_root() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let media = TempDir::new().expect("tempdir");
    let root = media.path().join("root");
    std::fs::create_dir_all(&root).expect("mkdir");
    save_roots(&storage, &[root]).await;
    let params = BrowseParams {
        path: Some("/etc".to_owned()),
    };
    let err = browse(State(storage), AppQuery::new(params))
        .await
        .expect_err("a real sub-path outside every root must still be forbidden");
    assert!(matches!(err, CiderError::Forbidden), "got {err:?}");
}

#[test]
fn with_no_saved_roots_the_picker_lists_the_top_folders_but_the_systems_and_ciders_own() {
    let machine = Machine::new();

    let listed = machine.picker(Vec::new(), &machine.data);

    assert_eq!(
        vec![machine.folder("downloads"), machine.folder("media")],
        listed,
        "no system folder, dot-folder, symlink, file or data folder is listed",
    );
}

#[test]
fn ciders_data_folder_is_left_out_however_its_path_is_written() {
    let machine = Machine::new();
    let written = machine.folder("media").join("..").join("data");

    let listed = machine.picker(Vec::new(), &written);

    assert!(
        !listed.contains(&machine.data),
        "the data folder is told by the folder it is, got {listed:?}",
    );
}

#[test]
fn saved_roots_stay_the_only_ones() {
    let machine = Machine::new();
    let saved = vec![machine.folder("media").join("movies")];

    let listed = machine.picker(saved.clone(), &machine.data);

    assert_eq!(saved, listed);
}

#[tokio::test]
async fn with_no_saved_roots_a_system_path_and_the_data_folder_stay_forbidden() {
    let TestStorage { storage, dir } = storage().await;
    for path in ["/etc".to_owned(), dir.path().to_string_lossy().into_owned()] {
        let params = BrowseParams {
            path: Some(path.clone()),
        };
        let err = browse(State(storage.clone()), AppQuery::new(params))
            .await
            .expect_err("neither is a folder the picker lists");
        assert!(matches!(err, CiderError::Forbidden), "{path}: got {err:?}");
    }
}

#[test]
fn ciders_data_folder_stays_out_where_another_mount_shows_it() {
    let machine = Machine::new();
    let own = OwnFolder::at(&machine.data).expect("the data folder is there");
    let media = machine.folder("media");
    std::fs::create_dir(machine.data.join("backups")).expect("mkdir");
    // The folder cider knows, met under another path, as a second mount of it is.
    let shown = media.join("cider");
    std::fs::rename(&machine.data, &shown).expect("move it");
    let roots = roots(&[&media]);

    assert_eq!(
        (
            Vec::<DirEntryView>::new(),
            [
                Err(BrowseReject::Forbidden),
                Err(BrowseReject::Forbidden),
                Err(BrowseReject::Forbidden),
            ],
        ),
        (
            list_subdirectories(&media, &own).expect("media lists"),
            [shown.clone(), shown.join("backups"), shown.join("nothing")]
                .map(|path| resolve_within_roots(&path, &roots, &own)),
        ),
    );
}

#[tokio::test]
async fn below_a_saved_root_ciders_data_folder_is_neither_listed_nor_opened() {
    let top = TempDir::new().expect("tempdir");
    let (storage, data) = data_below(top.path()).await;
    save_roots(&storage, &[top.path().to_path_buf()]).await;
    let link = top.path().join("link");
    std::os::unix::fs::symlink(&data, &link).expect("symlink");

    assert_eq!(
        vec![top.path().join("srv").join("media")],
        ask(&storage, &top.path().join("srv"))
            .await
            .expect("the folder around it lists"),
    );
    for path in [
        data.clone(),
        data.join("backups"),
        data.join("cider.db"),
        data.join("nothing-here"),
        link.clone(),
        link.join("backups"),
    ] {
        let answer = ask(&storage, &path).await;
        assert!(
            matches!(answer, Err(CiderError::Forbidden)),
            "{} answers like a path outside the roots, got {answer:?}",
            path.display(),
        );
    }
}

#[tokio::test]
async fn a_saved_root_in_ciders_data_folder_is_not_listed() {
    let top = TempDir::new().expect("tempdir");
    let (storage, data) = data_below(top.path()).await;
    let link = top.path().join("link");
    std::os::unix::fs::symlink(&data, &link).expect("symlink");
    let media = top.path().join("srv").join("media");
    let unmounted = top.path().join("nas");
    save_roots(
        &storage,
        &[
            data.clone(),
            data.join("backups"),
            link,
            media.clone(),
            unmounted.clone(),
        ],
    )
    .await;

    assert_eq!(
        vec![media, unmounted],
        ask(&storage, Path::new("/")).await.expect("the roots list"),
    );
}

#[test]
fn a_folder_cider_may_not_open_is_told_apart_from_one_that_is_gone() {
    let answers = as_plain_user(|| async {
        let TestStorage { storage, dir: _dir } = storage().await;
        let media = TempDir::new().expect("tempdir");
        let closed = media.path().join("closed");
        std::fs::create_dir_all(closed.join("below")).expect("mkdir");
        std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o000))
            .expect("another user's folder");
        save_roots(&storage, &[media.path().to_path_buf()]).await;

        let mut answers = Vec::new();
        for path in [
            closed.clone(),
            closed.join("below"),
            media.path().join("gone"),
        ] {
            answers.push(match ask(&storage, &path).await {
                Err(CiderError::BadRequest(message)) if message.contains("no access") => {
                    "no access"
                }
                Err(CiderError::NotFound) => "gone",
                _ => "another answer",
            });
        }
        std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o755))
            .expect("the folder unlocks");
        answers
    });

    assert_eq!(vec!["no access", "no access", "gone"], answers);
}

#[test]
fn resolve_with_no_roots_forbids_everything() {
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("anything");
    std::fs::create_dir_all(&path).expect("mkdir");
    let err = resolve(&path, &[]).expect_err("no roots forbids all");
    assert_eq!(BrowseReject::Forbidden, err);
}

// The blocking filesystem work must leave the async worker thread.
#[tokio::test]
async fn browse_blocking_runs_its_work_on_a_pool_thread() {
    let caller = std::thread::current().id();
    let ran_on = browse_blocking(PathBuf::from("/probe"), move || {
        Ok::<_, CiderError>(std::thread::current().id())
    })
    .await
    .expect("the blocking task completes");
    assert_ne!(
        caller, ran_on,
        "the filesystem work must run on a blocking-pool thread, not the async worker",
    );
}

// A panic inside the pool closure surfaces as a JoinError, not an unwind of
// the handler; the seam turns it into a typed 500 (the workspace denies panic).
#[tokio::test]
async fn browse_blocking_maps_a_panicked_task_to_internal() {
    let result: Result<(), CiderError> =
        browse_blocking(PathBuf::from("/probe"), || panic!("boom")).await;
    let err = result.expect_err("a panicked task cannot produce a value");
    assert!(
        matches!(err, CiderError::Internal(_)),
        "a panicked blocking task surfaces as a typed Internal error, not an unwind; got {err:?}",
    );
}

fn resolve(requested: &Path, roots: &[PathBuf]) -> Result<PathBuf, BrowseReject> {
    let elsewhere = TempDir::new().expect("tempdir");
    let own = OwnFolder::at(elsewhere.path()).expect("the data folder is there");
    resolve_within_roots(requested, roots, &own)
}

struct Machine {
    top: TempDir,
    data: PathBuf,
}

impl Machine {
    fn new() -> Self {
        let top = TempDir::new().expect("tempdir");
        for folder in ["media", "downloads", "data", "etc", "usr", "root", ".cache"] {
            std::fs::create_dir(top.path().join(folder)).expect("mkdir");
        }
        std::fs::write(top.path().join("swapfile"), b"").expect("write a file");
        std::os::unix::fs::symlink("/etc", top.path().join("linked")).expect("symlink");
        let data = top.path().join("data");
        Self { top, data }
    }

    fn folder(&self, name: &str) -> PathBuf {
        self.top.path().join(name)
    }

    fn picker(&self, saved: Vec<PathBuf>, data_dir: &Path) -> Vec<PathBuf> {
        let own = OwnFolder::at(data_dir).expect("the data folder is there");
        picker_roots(saved, self.top.path(), &own).expect("the top folder lists")
    }
}

async fn data_below(top: &Path) -> (Storage, PathBuf) {
    let data = top.join("srv").join("cider");
    std::fs::create_dir_all(data.join("backups")).expect("mkdir");
    std::fs::create_dir(top.join("srv").join("media")).expect("mkdir");
    let database = data.join("cider.db");
    seed_at(&database);
    let storage = Storage::open(&database).await.expect("the database opens");
    (storage, data)
}

async fn ask(storage: &Storage, path: &Path) -> Result<Vec<PathBuf>, CiderError> {
    let params = BrowseParams {
        path: Some(path.to_string_lossy().into_owned()),
    };
    let Json(listing) = browse(State(storage.clone()), AppQuery::new(params)).await?;
    Ok(listing
        .into_iter()
        .map(|entry| PathBuf::from(entry.path))
        .collect())
}
