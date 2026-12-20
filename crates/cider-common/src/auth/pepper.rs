//! Auto-generated api-key HMAC pepper.
//!
//! The pepper is the keyed-HMAC signing secret every API key is fingerprinted
//! under ([`super::api_key`]). It follows the `instance_key` lifecycle:
//! a `0600` sibling file of `cider.db`, drawn from the OS CSPRNG on first
//! run, read back verbatim on later runs, and deliberately **not** a DB row.
//!
//! Two facts distinguish it from `instance_key`. It is **variable length** — any
//! file of at least [`MIN_PEPPER_LEN`] bytes is read back verbatim; and its
//! regeneration is **guarded** — an absent file while keys already exist is a hard
//! error, never a silent regeneration.

use std::fs;
use std::io;
use std::path::Path;

use argon2::password_hash::rand_core::{OsRng, RngCore};
use thiserror::Error;
use zeroize::Zeroizing;

/// Bytes drawn for a freshly generated pepper — 256 bits, matching the
/// `instance_key` width.
const GENERATED_LEN: usize = 32;
/// Shortest api-key pepper accepted, in bytes: a shorter pepper file is refused.
/// Generated peppers are 32 bytes.
pub const MIN_PEPPER_LEN: usize = 16;
/// File name of the pepper, sited next to `cider.db` in the data dir.
pub const PEPPER_FILE_NAME: &str = "api_key_pepper";
/// Unix permission bits for the pepper file: owner read/write only (`0600`).
#[cfg(unix)]
const PEPPER_FILE_MODE: u32 = 0o600;

/// Errors raised while resolving the api-key pepper. Crypto-domain failures the
/// binary maps to a non-zero exit — never a panic, mirroring the crypto module's
/// `CryptoError`.
#[derive(Debug, Error)]
pub enum PepperError {
    /// The pepper file could not be read or written.
    #[error("api-key pepper io at {path}: {source}")]
    Io {
        /// Path of the pepper file involved.
        path: String,
        /// Underlying I/O error.
        #[source]
        source: io::Error,
    },
    /// The pepper file exists but is empty. An empty HMAC key would reject every
    /// presented key, so it is refused rather than used (fail closed).
    #[error("api-key pepper at {path} is empty; refusing an empty signing key")]
    Empty {
        /// Path of the empty pepper file.
        path: String,
    },
    /// The pepper file is shorter than [`MIN_PEPPER_LEN`]. Generated peppers are
    /// 32 bytes, so a file this short is almost certainly torn or corrupted;
    /// using it as a signing key would silently reject every issued key.
    #[error(
        "api-key pepper at {path} is {len} bytes; a valid pepper is at least 16 bytes \
         (generated peppers are 32). A file this short is likely torn or corrupted — \
         restore the pepper file from a data-dir backup"
    )]
    TooShort {
        /// Path of the too-short pepper file.
        path: String,
        /// Length of the file in bytes.
        len: usize,
    },
    /// The pepper file is absent while api keys already exist.
    #[error(
        "api-key pepper at {path} is missing but api keys already exist; refusing to regenerate \
         (every issued key would stop verifying). Restore the pepper file from a data-dir backup"
    )]
    MissingWithKeys {
        /// Path of the absent pepper file.
        path: String,
    },
}

/// How [`load_or_create`] obtained the pepper — drives the caller's log line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PepperSource {
    /// Freshly drawn from the OS CSPRNG (first run).
    Generated,
    /// Read verbatim from an existing file.
    Loaded,
}

/// The resolved pepper plus how it was obtained.
pub struct LoadedPepper {
    /// The pepper bytes, held in [`Zeroizing`] so they scrub on drop.
    pub bytes: Zeroizing<Vec<u8>>,
    /// Whether the pepper was generated or loaded.
    pub source: PepperSource,
}

/// Resolve the pepper at `path`, creating it on first run.
///
/// - present, non-empty, ≥ 16 bytes → read verbatim ([`PepperSource::Loaded`]).
/// - present, empty → [`PepperError::Empty`].
/// - present, < 16 bytes → [`PepperError::TooShort`].
/// - absent + `keys_exist` → [`PepperError::MissingWithKeys`].
/// - absent + no keys → `GENERATED_LEN` CSPRNG bytes ([`PepperSource::Generated`]).
///
/// Writes are atomic: bytes land in a `0600` sibling temp file, fsynced, then
/// renamed onto the target only if it is still absent. Losing that race means
/// another writer produced a complete file — that existing value is re-read and
/// returned as [`PepperSource::Loaded`] rather than clobbered.
///
/// `keys_exist` is whether any api key is already stored; the caller supplies it
/// so this stays storage-agnostic.
///
/// # Errors
/// [`PepperError::Io`] on a read/write failure; [`PepperError::Empty`] on a
/// present-but-empty file; [`PepperError::TooShort`] on a present file below the
/// length floor; [`PepperError::MissingWithKeys`] on an absent file with keys
/// present.
pub fn load_or_create(path: &Path, keys_exist: bool) -> Result<LoadedPepper, PepperError> {
    match fs::read(path) {
        Ok(bytes) => loaded(path, Zeroizing::new(bytes)),
        Err(source) if source.kind() == io::ErrorKind::NotFound => create(path, keys_exist),
        Err(source) => Err(pepper_io(path, source)),
    }
}

/// Validate freshly-read pepper bytes and wrap them as [`PepperSource::Loaded`].
/// Empty and torn-short files fail closed.
fn loaded(path: &Path, bytes: Zeroizing<Vec<u8>>) -> Result<LoadedPepper, PepperError> {
    if bytes.is_empty() {
        return Err(PepperError::Empty {
            path: path.display().to_string(),
        });
    }
    if bytes.len() < MIN_PEPPER_LEN {
        return Err(PepperError::TooShort {
            path: path.display().to_string(),
            len: bytes.len(),
        });
    }
    Ok(LoadedPepper {
        bytes,
        source: PepperSource::Loaded,
    })
}

fn create(path: &Path, keys_exist: bool) -> Result<LoadedPepper, PepperError> {
    if keys_exist {
        return Err(PepperError::MissingWithKeys {
            path: path.display().to_string(),
        });
    }
    let mut bytes = Zeroizing::new(vec![0_u8; GENERATED_LEN]);
    OsRng.fill_bytes(&mut bytes);
    match write_pepper_file(path, &bytes).map_err(|source| pepper_io(path, source))? {
        WriteOutcome::Written => Ok(LoadedPepper {
            bytes,
            source: PepperSource::Generated,
        }),
        WriteOutcome::TargetAppeared => reread(path),
    }
}

/// Re-read a pepper another writer produced while we were creating ours (lost
/// the create race). Returns their existing complete value rather than
/// clobbering it — last-write-wins would tear a pepper being read concurrently.
fn reread(path: &Path) -> Result<LoadedPepper, PepperError> {
    let bytes = fs::read(path)
        .map(Zeroizing::new)
        .map_err(|source| pepper_io(path, source))?;
    loaded(path, bytes)
}

/// Outcome of an atomic pepper write.
enum WriteOutcome {
    /// The temp file was renamed onto the target — this writer owns the pepper.
    Written,
    /// The target appeared before the rename (another writer won the race). The
    /// temp was discarded; the caller must re-read the existing file.
    TargetAppeared,
}

/// Atomically write `pepper` to `path`: full bytes to a `0600` sibling temp
/// file, fsynced, then renamed onto the target only if the target is still
/// absent. A lost race discards the temp and reports
/// [`WriteOutcome::TargetAppeared`]. The temp file is removed on every failure
/// path.
fn write_pepper_file(path: &Path, pepper: &[u8]) -> io::Result<WriteOutcome> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let tmp = dir.join(format!(".{PEPPER_FILE_NAME}.tmp-{}", std::process::id()));

    // A leftover temp from a crashed same-pid run would fail `create_new`; it is
    // ours by name and no live process shares our pid, so clear it first.
    let _ = fs::remove_file(&tmp);

    let mut file = open_temp(&tmp)?;
    if let Err(source) = io::Write::write_all(&mut file, pepper).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(&tmp);
        return Err(source);
    }
    drop(file);

    // Best-effort existence check immediately before the rename: a pepper that
    // appeared since we started means another writer produced a complete, valid
    // file — keep theirs, discard ours, never last-write-wins over a live read.
    if path.exists() {
        let _ = fs::remove_file(&tmp);
        return Ok(WriteOutcome::TargetAppeared);
    }
    if let Err(source) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(source);
    }
    Ok(WriteOutcome::Written)
}

/// Open the temp file owner-only (`0600` on Unix) with `create_new`.
#[cfg(unix)]
fn open_temp(tmp: &Path) -> io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt as _;

    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(PEPPER_FILE_MODE)
        .open(tmp)
}

/// Open the temp file with `create_new`. Non-Unix targets get no permission
/// hardening; cider ships on Linux, this branch keeps the crate compiling
/// elsewhere.
#[cfg(not(unix))]
fn open_temp(tmp: &Path) -> io::Result<fs::File> {
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(tmp)
}

/// Build a [`PepperError::Io`] for `path` from an underlying I/O error.
fn pepper_io(path: &Path, source: io::Error) -> PepperError {
    PepperError::Io {
        path: path.display().to_string(),
        source,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::fs;
    use std::path::{Path, PathBuf};

    use tempfile::TempDir;

    use super::{
        GENERATED_LEN, LoadedPepper, PEPPER_FILE_NAME, PepperError, PepperSource, load_or_create,
    };

    fn pepper_path(dir: &Path) -> PathBuf {
        dir.join(PEPPER_FILE_NAME)
    }

    #[test]
    fn first_run_generates_and_persists_a_pepper() {
        let dir = TempDir::new().expect("tempdir");
        let path = pepper_path(dir.path());
        assert!(!path.exists());

        let LoadedPepper { bytes, source } =
            load_or_create(&path, false).expect("first run generates");

        assert_eq!(PepperSource::Generated, source);
        assert_eq!(GENERATED_LEN, bytes.len());
        assert_eq!(
            GENERATED_LEN,
            fs::read(&path).expect("pepper written").len()
        );
    }

    #[test]
    fn second_run_reuses_the_same_value() {
        let dir = TempDir::new().expect("tempdir");
        let path = pepper_path(dir.path());
        let first = load_or_create(&path, false).expect("generate");
        // A later boot sees a stored key (keys_exist = true) and must reuse.
        let second = load_or_create(&path, true).expect("reuse");

        assert_eq!(PepperSource::Loaded, second.source);
        assert_eq!(first.bytes.as_slice(), second.bytes.as_slice());
    }

    #[test]
    fn missing_pepper_with_existing_keys_fails_closed() {
        let dir = TempDir::new().expect("tempdir");
        let path = pepper_path(dir.path());

        // `matches!` on the Result — LoadedPepper deliberately has no Debug (it
        // holds secret bytes), so `expect_err` is unavailable.
        assert!(matches!(
            load_or_create(&path, true),
            Err(PepperError::MissingWithKeys { .. }),
        ));
        assert!(
            !path.exists(),
            "failing closed must not create a fresh pepper",
        );
    }

    #[test]
    fn empty_pepper_file_is_refused() {
        let dir = TempDir::new().expect("tempdir");
        let path = pepper_path(dir.path());
        fs::write(&path, b"").expect("write empty pepper");

        assert!(matches!(
            load_or_create(&path, true),
            Err(PepperError::Empty { .. }),
        ));
    }

    #[test]
    fn torn_short_pepper_file_is_refused() {
        let dir = TempDir::new().expect("tempdir");
        let path = pepper_path(dir.path());
        // 8 bytes: non-empty but below the 16-byte floor — a torn/corrupted file.
        fs::write(&path, b"deadbeef").expect("write short pepper");

        assert!(matches!(
            load_or_create(&path, true),
            Err(PepperError::TooShort { len: 8, .. }),
        ));
    }

    #[test]
    fn exactly_sixteen_bytes_loads() {
        let dir = TempDir::new().expect("tempdir");
        let path = pepper_path(dir.path());
        // The floor is inclusive: exactly 16 bytes is accepted.
        fs::write(&path, b"0123456789abcdef").expect("write 16-byte pepper");

        let loaded = load_or_create(&path, true).expect("16 bytes loads");
        assert_eq!(PepperSource::Loaded, loaded.source);
        assert_eq!(16, loaded.bytes.len());
    }

    #[cfg(unix)]
    #[test]
    fn generated_pepper_file_is_owner_only() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = TempDir::new().expect("tempdir");
        let path = pepper_path(dir.path());
        let _pepper = load_or_create(&path, false).expect("generate");

        let meta = fs::metadata(&path).expect("pepper metadata");
        assert_eq!(0o600, meta.permissions().mode() & 0o777);
    }
}
