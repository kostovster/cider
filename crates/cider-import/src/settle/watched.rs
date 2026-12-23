use std::fs::File;
use std::io::{self, ErrorKind, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::{Arc, OnceLock};

// A parser reads an I/O error as the end or a fault of what it parses; the file
// keeps the first one, so a file that does not read is told apart from one that
// says nothing.
#[derive(Debug)]
pub struct WatchedFile {
    file: File,
    failure: Arc<OnceLock<io::Error>>,
}

// Read once the file and every clone of its watch are gone.
#[derive(Debug)]
pub struct Watch(Arc<OnceLock<io::Error>>);

impl Watch {
    pub fn failure(self) -> Option<io::Error> {
        Arc::into_inner(self.0).and_then(OnceLock::into_inner)
    }
}

impl WatchedFile {
    pub fn open_blocking(path: &Path) -> io::Result<(Self, Watch)> {
        let file = File::open(path)?;
        let failure = Arc::new(OnceLock::new());
        let watch = Watch(Arc::clone(&failure));
        Ok((Self { file, failure }, watch))
    }

    pub const fn file(&self) -> &File {
        &self.file
    }

    fn kept<T>(&self, result: io::Result<T>) -> io::Result<T> {
        result.map_err(|err| {
            let kind = err.kind();
            // An interrupted read is tried again, and a place no file has is one the
            // parsed bytes named.
            if !matches!(kind, ErrorKind::Interrupted | ErrorKind::InvalidInput) {
                self.failure.get_or_init(|| err);
            }
            io::Error::from(kind)
        })
    }
}

impl Read for WatchedFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read = self.file.read(buf);
        self.kept(read)
    }
}

impl Seek for WatchedFile {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let at = self.file.seek(pos);
        self.kept(at)
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used)]
    use std::io::{ErrorKind, Read as _, Seek as _, SeekFrom};

    use super::WatchedFile;

    #[test]
    fn a_read_that_fails_is_kept_and_a_place_no_file_has_is_not() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (mut folder, folder_watch) = WatchedFile::open_blocking(dir.path()).expect("it opens");
        let path = dir.path().join("video");
        std::fs::write(&path, b"video").expect("write");
        let (mut file, file_watch) = WatchedFile::open_blocking(&path).expect("it opens");

        let unread = folder.read(&mut [0; 4]).map_err(|err| err.kind());
        let nowhere = file.seek(SeekFrom::Current(-1)).map_err(|err| err.kind());
        drop((folder, file));

        assert_eq!(
            (
                Err(ErrorKind::IsADirectory),
                Some(ErrorKind::IsADirectory),
                Err(ErrorKind::InvalidInput),
                None,
            ),
            (
                unread,
                folder_watch.failure().map(|err| err.kind()),
                nowhere,
                file_watch.failure().map(|err| err.kind()),
            ),
        );
    }
}
