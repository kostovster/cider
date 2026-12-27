//! A secret of this installation, kept in a file of its own.

use std::fs;
use std::io;
use std::io::Write as _;
use std::path::Path;

use crate::path;

#[cfg(unix)]
const MODE: u32 = 0o600;
const ASIDE_EXTENSION: &str = "new";

/// What became of a secret that was to get its file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Created {
    /// The file holds it.
    Written,
    /// The name is another start's by now, or a link's, and stays as it is.
    TargetAppeared,
}

/// Create the file `path` holding `secret`, readable by its owner alone. A stop
/// or a power cut leaves the whole file or none, and of several starts at once
/// one alone writes it.
///
/// # Errors
/// The failure of the disk.
pub fn create(path: &Path, secret: &[u8]) -> io::Result<Created> {
    let folder = fs::File::open(path::folder_of(path))?;
    // On the folder, since starts in two containers share nothing else; held until its last sync.
    folder.lock()?;
    if is_taken(path)? {
        Ok(Created::TargetAppeared)
    } else {
        write_new(&folder, path, secret).map(|()| Created::Written)
    }
}

fn write_new(folder: &fs::File, path: &Path, secret: &[u8]) -> io::Result<()> {
    let aside = path.with_added_extension(ASIDE_EXTENSION);
    // A stopped start's: no live one has it while the folder is locked.
    let _ = fs::remove_file(&aside);
    write(&aside, secret)
        .and_then(|()| fs::rename(&aside, path))
        .and_then(|()| folder.sync_all())
}

// A link that leads nowhere counts: its place may be a disk that is not mounted yet.
fn is_taken(path: &Path) -> io::Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

// On the disk for good before it gets its name: a rename alone can outlive the content in a power cut.
fn write(aside: &Path, secret: &[u8]) -> io::Result<()> {
    let mut file = open_new(aside)?;
    file.write_all(secret).and_then(|()| file.sync_all())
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
    use std::sync::Barrier;
    use std::thread;

    use tempfile::TempDir;

    use super::{Created, create};

    #[test]
    fn a_secret_gets_its_file_and_leaves_nothing_beside_it() {
        let dir = TempDir::new().expect("a folder");
        let path = dir.path().join("key");
        fs::write(dir.path().join("key.new"), "half").expect("what a stopped start left");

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
        fs::write(&path, "another start's").expect("a file");

        let created = create(&path, b"secret").expect("the look at the name");

        assert_eq!(
            (
                Created::TargetAppeared,
                b"another start's".to_vec(),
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
    fn of_several_starts_at_once_one_alone_writes_the_file() {
        for _ in 0..20 {
            let dir = TempDir::new().expect("a folder");
            let path = dir.path().join("key");
            let together = Barrier::new(4);
            let start = |secret: u8| {
                together.wait();
                create(&path, &[secret; 32]).expect("a start gets on")
            };
            let created = thread::scope(|scope| {
                [1, 2, 3, 4]
                    .map(|secret| (secret, scope.spawn(move || start(secret))))
                    .map(|(secret, started)| (secret, started.join().expect("a start")))
            });

            let written: Vec<u8> = created
                .into_iter()
                .filter(|(_, created)| *created == Created::Written)
                .map(|(secret, _)| secret)
                .collect();
            assert_eq!(1, written.len(), "one alone writes: {created:?}");
            assert_eq!(
                (vec![written[0]; 32], vec!["key".to_owned()]),
                (fs::read(&path).expect("the file"), names(dir.path())),
            );
        }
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
}
