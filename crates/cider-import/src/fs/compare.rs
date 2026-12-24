//! Whether two files hold the same bytes.

use std::fs::File;
use std::io::Read;
use std::path::Path;

use super::FileOpError;

// A video file is multi-GB, so a whole read would OOM; a smaller chunk
// multiplies read syscalls.
const COMPARE_CHUNK_BYTES: usize = 64 * 1024;

/// Whether the files at `a` and `b` hold the same bytes.
///
/// # Errors
/// [`FileOpError::PermissionDenied`] or [`FileOpError::Io`] when either file
/// cannot be opened or read.
pub fn same_bytes_blocking(a: &Path, b: &Path) -> Result<bool, FileOpError> {
    let open = |path: &Path| File::open(path).map_err(|source| FileOpError::from_io(path, source));
    let (mut file_a, mut file_b) = (open(a)?, open(b)?);
    if file_a.metadata().map(|m| m.len()).ok() == file_b.metadata().map(|m| m.len()).ok() {
        same_streams_blocking(&mut file_a, a, &mut file_b, b)
    } else {
        Ok(false)
    }
}

/// Whether two readers yield the same bytes to their ends; `a_path` and
/// `b_path` name what they read.
///
/// # Errors
/// [`FileOpError::PermissionDenied`] or [`FileOpError::Io`] when a read fails.
pub fn same_streams_blocking<A, B>(
    a: &mut A,
    a_path: &Path,
    b: &mut B,
    b_path: &Path,
) -> Result<bool, FileOpError>
where
    A: Read,
    B: Read,
{
    let (mut buf_a, mut buf_b) = (
        vec![0u8; COMPARE_CHUNK_BYTES],
        vec![0u8; COMPARE_CHUNK_BYTES],
    );
    loop {
        let read_a = read_full_blocking(a, &mut buf_a, a_path)?;
        let read_b = read_full_blocking(b, &mut buf_b, b_path)?;
        if buf_a[..read_a] != buf_b[..read_b] {
            break Ok(false);
        }
        if read_a == 0 {
            break Ok(true);
        }
    }
}

// A plain `read` may stop short mid-file; filling the buffer keeps the two
// streams in step, so a short read never reads as a mismatch.
fn read_full_blocking<R>(reader: &mut R, buf: &mut [u8], path: &Path) -> Result<usize, FileOpError>
where
    R: Read,
{
    let mut filled = 0;
    while filled < buf.len() {
        let n = reader
            .read(&mut buf[filled..])
            .map_err(|source| FileOpError::from_io(path, source))?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    Ok(filled)
}

#[cfg(test)]
mod test;
