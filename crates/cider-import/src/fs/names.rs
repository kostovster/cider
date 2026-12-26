//! Whether two paths are two names on the disk, or one spelled in two ways.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use super::{self as fs, FileIdentity, FileOpError};

/// Whether the disk holds the files `a` and `b` lead to under two names, by
/// what lies there and not by how the paths are spelled. A disk that does not
/// tell upper from lower case, or one Unicode form of a letter from another,
/// takes two spellings for one name.
///
/// # Errors
/// [`FileOpError::PermissionDenied`] or [`FileOpError::Io`] when a path does
/// not resolve or a folder does not read, [`FileOpError::Task`] when the
/// blocking task did not complete.
pub async fn are_two(a: &Path, b: &Path) -> Result<bool, FileOpError> {
    let (left, right) = (a.to_path_buf(), b.to_path_buf());
    fs::blocking(a, move || are_two_blocking(&left, &right)).await
}

pub fn are_two_blocking(a: &Path, b: &Path) -> Result<bool, FileOpError> {
    let (a, b) = (Spelling::read_blocking(a)?, Spelling::read_blocking(b)?);
    two_entries(&a, &b, || listing_blocking(&a.folder))
}

// How a path spells the name of a file in the folder it lies in.
struct Spelling {
    folder: PathBuf,
    identity: FileIdentity,
    name: OsString,
}

impl Spelling {
    fn read_blocking(path: &Path) -> Result<Self, FileOpError> {
        let unread = |err| FileOpError::from_io(path, err);
        let resolved = std::fs::canonicalize(path).map_err(unread)?;
        let folder = resolved.parent().unwrap_or(&resolved).to_path_buf();
        Ok(Self {
            identity: std::fs::metadata(&folder)
                .map(|meta| FileIdentity::of(&meta))
                .map_err(unread)?,
            name: resolved.file_name().unwrap_or_default().to_owned(),
            folder,
        })
    }
}

fn two_entries<L>(a: &Spelling, b: &Spelling, listing: L) -> Result<bool, FileOpError>
where
    L: FnOnce() -> Result<BTreeSet<OsString>, FileOpError>,
{
    if !a.identity.same_inode(b.identity) {
        Ok(true)
    } else if a.name == b.name {
        Ok(false)
    } else {
        listing().map(|names| names.contains(&a.name) && names.contains(&b.name))
    }
}

fn listing_blocking(folder: &Path) -> Result<BTreeSet<OsString>, FileOpError> {
    std::fs::read_dir(folder)
        .and_then(|entries| {
            entries
                .map(|entry| entry.map(|entry| entry.file_name()))
                .collect()
        })
        .map_err(|err| FileOpError::from_io(folder, err))
}

#[cfg(test)]
mod test {
    use std::path::{Path, PathBuf};

    use tempfile::TempDir;

    use super::{Spelling, are_two, two_entries};
    use crate::fs::FileIdentity;
    use crate::fs::test::write;

    const COMPOSED: &str = "01 - D\u{e9}j\u{e0}.flac";
    const DECOMPOSED: &str = "01 - De\u{301}ja\u{300}.flac";

    fn spelled(folder: &Path, name: &str) -> Spelling {
        let meta = std::fs::metadata(folder).expect("a folder");
        Spelling {
            folder: folder.to_path_buf(),
            identity: FileIdentity::of(&meta),
            name: name.into(),
        }
    }

    // No disk of a test machine folds names, so what one lists is made up.
    #[test]
    fn in_one_folder_two_names_are_two_only_while_it_lists_both() {
        let folder = TempDir::new().expect("folder");
        let two = |a: &str, b: &str, listed: &[&str]| {
            two_entries(
                &spelled(folder.path(), a),
                &spelled(folder.path(), b),
                || Ok(listed.iter().map(Into::into).collect()),
            )
            .expect("the listing reads")
        };

        assert_eq!(
            [true, false, false, false, false, false],
            [
                two(COMPOSED, DECOMPOSED, &[COMPOSED, DECOMPOSED]),
                two(COMPOSED, DECOMPOSED, &[COMPOSED]),
                two(COMPOSED, DECOMPOSED, &[DECOMPOSED]),
                two("01 - Sun.flac", "01 - sun.flac", &["01 - sun.flac"]),
                two(COMPOSED, COMPOSED, &[COMPOSED]),
                two(COMPOSED, DECOMPOSED, &[]),
            ],
        );
    }

    #[test]
    fn in_two_folders_two_names_are_two_however_alike() {
        let (one, other) = (
            TempDir::new().expect("folder"),
            TempDir::new().expect("folder"),
        );

        let two = two_entries(
            &spelled(one.path(), COMPOSED),
            &spelled(other.path(), COMPOSED),
            || panic!("a folder nobody needs to list"),
        );

        assert!(two.expect("nothing is read"), "two folders hold two names");
    }

    #[tokio::test]
    async fn two_names_on_this_disk_are_told_from_two_ways_to_one() {
        let root = TempDir::new().expect("root");
        let at = |below: &str| root.path().join(below);
        write(&at("New/01.flac"), b"audio");
        std::fs::create_dir(at("Old")).expect("mkdir");
        for second in ["New/02.flac", "Old/01.flac"] {
            std::fs::hard_link(at("New/01.flac"), at(second)).expect("a second name");
        }
        std::os::unix::fs::symlink(at("New"), at("Linked")).expect("a linked folder");
        std::os::unix::fs::symlink(at("New/01.flac"), at("Old/linked.flac"))
            .expect("a linked file");
        let first = at("New/01.flac");
        let two = async |other: PathBuf| are_two(&first, &other).await;

        let mut told = Vec::new();
        for other in [
            "New/02.flac",
            "Old/01.flac",
            "New/01.flac",
            "Linked/01.flac",
            "New/../New/01.flac",
            "Old/linked.flac",
        ] {
            told.push(two(at(other)).await.expect("both stand"));
        }

        assert_eq!(vec![true, true, false, false, false, false], told);
        assert!(
            two(at("New/gone.flac")).await.is_err(),
            "a name that is not there says nothing",
        );
    }
}
