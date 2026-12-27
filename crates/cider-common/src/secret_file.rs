//! A secret of this installation, kept in a file of its own.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::Path;

// Owner read and write only.
#[cfg(unix)]
const MODE: u32 = 0o600;

/// What became of a secret that was to get its file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Created {
    /// The file holds it.
    Written,
    /// Another writer's file has the name by now and stays as it is.
    TargetAppeared,
}

/// Create the file `path` holding `secret`, readable by its owner alone. A stop
/// or a power cut leaves the whole file or none.
///
/// # Errors
/// The failure of the disk; the name is then free.
pub fn create(path: &Path, secret: &[u8]) -> io::Result<Created> {
    let mut name = OsString::from(".");
    name.push(path.file_name().unwrap_or_default());
    name.push(format!(".tmp-{}", std::process::id()));
    let aside = path.with_file_name(name);
    // One a stopped run of the same process id left; no live process shares it.
    let _ = fs::remove_file(&aside);
    let created = write(&aside, secret).and_then(|()| take_name(&aside, path));
    if !matches!(created, Ok(Created::Written)) {
        let _ = fs::remove_file(&aside);
    }
    created
}

// On the disk for good before it gets its name: a rename alone can outlive the content in a power cut.
fn write(aside: &Path, secret: &[u8]) -> io::Result<()> {
    let mut file = open_new(aside)?;
    io::Write::write_all(&mut file, secret).and_then(|()| file.sync_all())
}

fn take_name(aside: &Path, path: &Path) -> io::Result<Created> {
    if path.exists() {
        return Ok(Created::TargetAppeared);
    }
    fs::rename(aside, path).map(|()| Created::Written)
}

#[cfg(unix)]
fn open_new(path: &Path) -> io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt as _;

    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(MODE)
        .open(path)
}

// Non-Unix targets get no permission hardening; cider ships on Linux, this branch keeps the crate compiling elsewhere.
#[cfg(not(unix))]
fn open_new(path: &Path) -> io::Result<fs::File> {
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use tempfile::TempDir;

    use super::{Created, create};

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .expect("the folder lists")
            .map(|entry| {
                let name = entry.expect("an entry").file_name();
                name.to_string_lossy().into_owned()
            })
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_secret_gets_its_file_and_leaves_nothing_beside_it() {
        let dir = TempDir::new().expect("a folder");
        let path = dir.path().join("key");
        let left_by_a_stop = dir.path().join(format!(".key.tmp-{}", std::process::id()));
        fs::write(&left_by_a_stop, "half").expect("a file aside");

        let created = create(&path, b"secret").expect("the file is written");

        assert_eq!(
            (Created::Written, b"secret".to_vec(), vec!["key".to_owned()]),
            (
                created,
                fs::read(&path).expect("the secret"),
                names(dir.path())
            ),
        );
    }

    #[test]
    fn a_file_that_is_there_stays_as_it_is() {
        let dir = TempDir::new().expect("a folder");
        let path = dir.path().join("key");
        fs::write(&path, "another writer's").expect("a file");

        let created = create(&path, b"secret").expect("the look at the name");

        assert_eq!(
            (
                Created::TargetAppeared,
                b"another writer's".to_vec(),
                vec!["key".to_owned()],
            ),
            (
                created,
                fs::read(&path).expect("the file"),
                names(dir.path())
            ),
        );
    }

    #[test]
    fn a_folder_that_is_not_there_is_an_error_and_is_not_made() {
        let dir = TempDir::new().expect("a folder");

        let created = create(&dir.path().join("gone/key"), b"secret");

        assert!(created.is_err(), "nowhere to write: {created:?}");
        assert!(names(dir.path()).is_empty(), "nothing is made");
    }

    #[cfg(unix)]
    #[test]
    fn only_the_owner_reads_the_file() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = TempDir::new().expect("a folder");
        let path = dir.path().join("key");
        create(&path, b"secret").expect("the file is written");

        let mode = fs::metadata(&path).expect("the file").permissions().mode();
        assert_eq!(0o600, mode & 0o777);
    }
}
