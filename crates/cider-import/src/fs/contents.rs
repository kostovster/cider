//! What a library folder holds.

use std::path::{Path, PathBuf};

use super::{self as fs, FileIdentity, FileOpError, prune};

/// An entry somewhere below a folder that is itself no folder: a file, or
/// something that only stands in a file's place, such as a symbolic link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderEntry {
    pub path: PathBuf,
    pub identity: FileIdentity,
}

/// Every entry below `folder` that is no folder, by path, but the files a
/// desktop system leaves behind and what lies in one of the `library` folders
/// below it; a symbolic link is listed, never entered.
///
/// # Errors
/// [`FileOpError::PermissionDenied`] or [`FileOpError::Io`] when `folder` or a
/// folder below it cannot be read, [`FileOpError::Task`] when the blocking task
/// did not complete.
pub async fn contents(
    folder: &Path,
    library: Vec<PathBuf>,
) -> Result<Vec<FolderEntry>, FileOpError> {
    let top = folder.to_path_buf();
    fs::blocking(folder, move || contents_blocking(top, &library)).await
}

fn contents_blocking(top: PathBuf, library: &[PathBuf]) -> Result<Vec<FolderEntry>, FileOpError> {
    let mut found = Vec::new();
    let mut folders = vec![top];
    while let Some(folder) = folders.pop() {
        let unread = |err| FileOpError::from_io(&folder, err);
        for entry in std::fs::read_dir(&folder).map_err(unread)? {
            let entry = entry.map_err(unread)?;
            let path = entry.path();
            if library.contains(&path) {
                continue;
            }
            let meta = entry
                .metadata()
                .map_err(|err| FileOpError::from_io(&path, err))?;
            if meta.is_dir() {
                folders.push(path);
            } else if !(meta.is_file() && prune::is_system_file(&entry.file_name())) {
                found.push(FolderEntry {
                    path,
                    identity: FileIdentity::of(&meta),
                });
            }
        }
    }
    found.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(found)
}

/// The first of `folders` where something else stands: a file, or a symbolic
/// link whatever it leads to; one that names nothing is passed over.
///
/// # Errors
/// [`FileOpError::PermissionDenied`] or [`FileOpError::Io`] when a stat fails
/// otherwise, [`FileOpError::Task`] when the blocking task did not complete.
pub async fn first_no_folder(folders: Vec<PathBuf>) -> Result<Option<FolderEntry>, FileOpError> {
    let Some(context) = folders.first().cloned() else {
        return Ok(None);
    };
    fs::blocking(&context, move || {
        for path in folders {
            match std::fs::symlink_metadata(&path) {
                Ok(meta) if !meta.is_dir() => {
                    let identity = FileIdentity::of(&meta);
                    return Ok(Some(FolderEntry { path, identity }));
                }
                Ok(_folder) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(FileOpError::from_io(&path, err)),
            }
        }
        Ok(None)
    })
    .await
}

#[cfg(test)]
mod test {
    use std::path::PathBuf;

    use tempfile::TempDir;

    use super::{contents, first_no_folder};
    use crate::fs::test::write;

    #[tokio::test]
    async fn a_folder_lists_what_lies_at_any_depth_but_system_files_and_library_folders() {
        let folder = TempDir::new().expect("folder");
        for below in [
            "02.flac",
            "01.flac",
            "Scans/back.jpg",
            ".DS_Store",
            "Scans/THUMBS.DB",
            "desktop.ini",
            "Archive/Artist/03.flac",
        ] {
            write(&folder.path().join(below), b"bytes");
        }
        std::os::unix::fs::symlink(folder.path().join("Scans"), folder.path().join("linked"))
            .expect("symlink");
        let library = vec![folder.path().join("Archive"), folder.path().to_path_buf()];

        let listed: Vec<(String, bool)> = contents(folder.path(), library)
            .await
            .expect("the folder reads")
            .into_iter()
            .map(|entry| {
                let below = entry.path.strip_prefix(folder.path()).expect("below");
                (
                    below.display().to_string(),
                    entry.identity.is_regular_file(),
                )
            })
            .collect();

        assert_eq!(
            vec![
                ("01.flac".to_owned(), true),
                ("02.flac".to_owned(), true),
                ("Scans/back.jpg".to_owned(), true),
                ("linked".to_owned(), false),
            ],
            listed,
        );
        assert!(
            contents(&folder.path().join("gone"), Vec::new())
                .await
                .is_err(),
            "a folder that is not there is an error, never an empty one",
        );
    }

    #[tokio::test]
    async fn a_file_or_a_symlink_where_a_folder_belongs_is_found() {
        let folder = TempDir::new().expect("folder");
        let real = folder.path().join("real");
        let linked = folder.path().join("linked");
        let file = folder.path().join("file");
        std::fs::create_dir(&real).expect("mkdir");
        std::os::unix::fs::symlink(&real, &linked).expect("symlink");
        write(&file, b"bytes");
        let gone = folder.path().join("gone");
        let found = async |paths: &[&PathBuf]| {
            first_no_folder(paths.iter().map(|&path| path.clone()).collect())
                .await
                .expect("stats")
                .map(|entry| (entry.path, entry.identity.is_regular_file()))
        };

        assert_eq!(
            (
                None,
                Some((linked.clone(), false)),
                Some((file.clone(), true))
            ),
            (
                found(&[&gone, &real]).await,
                found(&[&gone, &real, &linked]).await,
                // What would lie below a file is never looked at.
                found(&[&file, &file.join("below")]).await,
            ),
        );
    }
}
