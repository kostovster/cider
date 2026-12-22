//! What cider can do with a folder on the disk, and which folder a path is.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use cider_import::fs::FileIdentity;
use rustix::fs::{Access, AtFlags, CWD};

/// What cider can do with a library folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderAccess {
    /// It may list, enter and write to it.
    Ready,
    /// It may list and enter it, not write to it.
    ReadOnly,
    /// A folder is there that it may not list or enter.
    Closed,
    /// No folder is at the path, or an empty one where files are known to be,
    /// as an unmounted disk leaves its mount point.
    Missing,
}

/// Judges library folders, and logs why one is closed or read-only each time
/// that changes. Clones share what was logged.
#[derive(Debug, Clone, Default)]
pub struct FolderJudge {
    logged: Arc<Mutex<HashMap<PathBuf, String>>>,
}

impl FolderJudge {
    /// What cider can do with the folder at `path`; `holds_files` when files are
    /// known to be in it. Blocks on the disk.
    #[must_use]
    pub fn judge(&self, path: &Path, holds_files: bool) -> FolderAccess {
        let (access, error) = look(path, holds_files);
        self.log(path, access, error.as_ref());
        access
    }

    fn log(&self, path: &Path, access: FolderAccess, error: Option<&io::Error>) {
        let mut logged = match self.logged.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let reason = error.map(|error| format!("{access:?}: {error}"));
        let before = match reason.clone() {
            Some(reason) => logged.insert(path.to_path_buf(), reason),
            None => logged.remove(path),
        };
        drop(logged);
        if before != reason
            && let Some(error) = error
        {
            tracing::warn!(
                folder = %path.display(),
                access = ?access,
                error = %error,
                "[folders] cider cannot fully use a library folder",
            );
        }
    }
}

/// Which folder `path` leads to, through any link, mount or spelling; `None`
/// when it leads to none cider can see.
pub(crate) fn identity(path: &Path) -> Option<FileIdentity> {
    std::fs::metadata(path)
        .ok()
        .map(|found| FileIdentity::of(&found))
}

enum Contents {
    NoFolder,
    Empty,
    Files,
}

fn look(path: &Path, holds_files: bool) -> (FolderAccess, Option<io::Error>) {
    match contents(path) {
        Ok(Contents::NoFolder) => (FolderAccess::Missing, None),
        Ok(Contents::Empty) if holds_files => (FolderAccess::Missing, None),
        Ok(Contents::Empty | Contents::Files) => match may_write(path) {
            Ok(()) => (FolderAccess::Ready, None),
            Err(error) => (FolderAccess::ReadOnly, Some(error)),
        },
        Err(error) => (FolderAccess::Closed, Some(error)),
    }
}

fn contents(path: &Path) -> io::Result<Contents> {
    if is_there(path)? {
        let first = std::fs::read_dir(path)?.next().transpose()?;
        // A folder that lists may still not be entered; reaching its own `.` asks for that right.
        std::fs::metadata(path.join("."))?;
        Ok(first.map_or(Contents::Empty, |_entry| Contents::Files))
    } else {
        Ok(Contents::NoFolder)
    }
}

fn is_there(path: &Path) -> io::Result<bool> {
    match std::fs::metadata(path) {
        Ok(found) => Ok(found.is_dir()),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

fn may_write(path: &Path) -> io::Result<()> {
    rustix::fs::accessat(
        CWD,
        path,
        Access::WRITE_OK | Access::EXEC_OK,
        AtFlags::EACCESS,
    )
    .map_err(io::Error::from)
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used)]

    use std::os::unix::fs::PermissionsExt as _;
    use std::path::Path;

    use cider_test_support::as_plain_user;
    use tempfile::TempDir;

    use super::{FolderAccess, FolderJudge, identity};

    #[test]
    fn a_path_with_no_folder_is_missing() {
        let dir = TempDir::new().expect("tempdir");
        let file = dir.path().join("Heat.mkv");
        std::fs::write(&file, b"bytes").expect("write");

        assert_eq!(
            [FolderAccess::Missing; 3],
            [file.clone(), file.join("below"), dir.path().join("nothing")]
                .map(|path| judged(&path, false)),
        );
    }

    #[test]
    fn a_folder_is_judged_there_then_open_then_empty_then_writable() {
        const OPEN: u32 = 0o755;
        const READ_ONLY: u32 = 0o555;
        const NOT_ENTERED: u32 = 0o644;
        const NOT_LISTED: u32 = 0o311;
        const SHUT: u32 = 0o000;
        // Mode, whether a file is in it, whether one is known to be.
        let cases = [
            ((OPEN, true, true), FolderAccess::Ready),
            ((OPEN, false, false), FolderAccess::Ready),
            ((OPEN, false, true), FolderAccess::Missing),
            ((READ_ONLY, true, true), FolderAccess::ReadOnly),
            ((READ_ONLY, false, false), FolderAccess::ReadOnly),
            ((READ_ONLY, false, true), FolderAccess::Missing),
            ((NOT_ENTERED, true, true), FolderAccess::Closed),
            ((NOT_ENTERED, false, true), FolderAccess::Closed),
            ((NOT_LISTED, true, true), FolderAccess::Closed),
            ((SHUT, true, true), FolderAccess::Closed),
        ];

        let seen = cases.map(|((mode, has_a_file, holds_files), _expected)| {
            as_plain_user(move || async move {
                let dir = TempDir::new().expect("tempdir");
                if has_a_file {
                    std::fs::write(dir.path().join("Heat.mkv"), b"bytes").expect("write");
                }
                set_mode(dir.path(), mode);
                let access = judged(dir.path(), holds_files);
                set_mode(dir.path(), OPEN);
                access
            })
        });

        assert_eq!(cases.map(|(_folder, expected)| expected), seen);
    }

    #[test]
    fn two_ways_to_one_folder_have_one_identity() {
        let dir = TempDir::new().expect("tempdir");
        let movies = dir.path().join("movies");
        std::fs::create_dir(&movies).expect("mkdir");
        let link = dir.path().join("films");
        std::os::unix::fs::symlink(&movies, &link).expect("symlink");
        let same = |path: &Path| {
            identity(path)
                .zip(identity(&movies))
                .is_some_and(|(one, other)| one.same_inode(other))
        };

        assert_eq!(
            [true, true, false, false],
            [
                same(&link),
                same(&movies.join("..").join("movies")),
                same(dir.path()),
                same(&dir.path().join("nothing")),
            ],
        );
    }

    fn judged(path: &Path, holds_files: bool) -> FolderAccess {
        FolderJudge::default().judge(path, holds_files)
    }

    fn set_mode(path: &Path, mode: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
            .expect("set the folder's mode");
    }
}
