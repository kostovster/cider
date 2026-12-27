//! At-rest secret encryption.
//!
//! [`Encryptor`] wraps XChaCha20-Poly1305 over a per-instance 256-bit key read
//! from `<data_dir>/instance_key`. The 192-bit nonce removes the nonce-reuse
//! footgun of AES-GCM: a fresh random nonce per [`Encryptor::encrypt`] call has
//! a negligible collision probability over any realistic number of secrets.
//!
//! The stored blob is `nonce || ciphertext+tag` — the 24-byte nonce is
//! prepended so [`Encryptor::decrypt`] can split it back out without a side
//! channel. Losing `instance_key` means losing access to every encrypted
//! column; the key lives next to `cider.db` in the data dir so a data-dir
//! backup captures it.
//!
//! Gated behind the crate's `crypto` feature so a plain build pulls no
//! `chacha20poly1305`.

use std::fs;
use std::io;
use std::path::Path;

use chacha20poly1305::AeadCore as _;
use chacha20poly1305::KeyInit as _;
use chacha20poly1305::XChaCha20Poly1305;
use chacha20poly1305::XNonce;
use chacha20poly1305::aead::Aead as _;
use chacha20poly1305::aead::OsRng;
use thiserror::Error;
use zeroize::Zeroizing;

use crate::secret_file::{self, Created};

const KEY_LEN: usize = 32;
const NONCE_LEN: usize = 24;
const KEY_FILE_NAME: &str = "instance_key";

/// Errors raised by [`Encryptor`] construction and use.
#[derive(Debug, Error)]
pub enum CryptoError {
    /// The key file could not be read or written.
    #[error("instance key io at {path}: {source}")]
    KeyIo {
        /// Path of the key file involved.
        path: String,
        /// Underlying I/O error.
        #[source]
        source: io::Error,
    },
    /// The key file exists but does not hold exactly `KEY_LEN` bytes — it is
    /// truncated, padded, or otherwise corrupt.
    #[error("instance key at {path} is malformed: expected {expected} bytes, found {found}")]
    MalformedKey {
        /// Path of the malformed key file.
        path: String,
        /// Expected key length in bytes.
        expected: usize,
        /// Actual length read from disk.
        found: usize,
    },
    /// A stored blob is shorter than the prepended nonce, so it cannot have been
    /// produced by [`Encryptor::encrypt`].
    #[error("ciphertext too short: {found} bytes, need at least {minimum}")]
    CiphertextTooShort {
        /// Length of the supplied blob.
        found: usize,
        /// Minimum length a valid blob can have (the nonce alone).
        minimum: usize,
    },
    /// Authenticated decryption failed: the blob was tampered with, truncated,
    /// or encrypted under a different key.
    #[error("decryption failed: ciphertext is corrupt or was encrypted under a different key")]
    Decryption,
    /// Authenticated encryption failed. Unreachable for plaintext within the
    /// XChaCha20-Poly1305 size bound; surfaced as a typed error rather than an
    /// `expect` to honour the crate's no-panic rule.
    #[error("encryption failed")]
    Encryption,
}

/// XChaCha20-Poly1305 encryptor over a per-instance key.
pub struct Encryptor {
    cipher: XChaCha20Poly1305,
}

impl Encryptor {
    /// Bind an encryptor to the per-instance key under `data_dir`.
    ///
    /// On first run the key file is absent: `KEY_LEN` bytes are drawn from the
    /// OS CSPRNG, written to `<data_dir>/instance_key` with mode `0600`, and
    /// used. On a later run the existing file is read; a file whose length is
    /// not exactly `KEY_LEN` yields [`CryptoError::MalformedKey`] rather than a
    /// panic.
    ///
    /// # Errors
    /// [`CryptoError::KeyIo`] if the key file cannot be read or written;
    /// [`CryptoError::MalformedKey`] if an existing key file has the wrong length.
    pub fn load(data_dir: &Path) -> Result<Self, CryptoError> {
        read_or_create_key(&data_dir.join(KEY_FILE_NAME)).map(|key| Self::over(&key))
    }

    /// Bind an encryptor to the per-instance key `data_dir` already holds,
    /// creating none.
    ///
    /// # Errors
    /// [`CryptoError::KeyIo`] if the key file is absent or cannot be read;
    /// [`CryptoError::MalformedKey`] if it has the wrong length.
    pub fn load_existing(data_dir: &Path) -> Result<Self, CryptoError> {
        read_existing_key(&data_dir.join(KEY_FILE_NAME)).map(|key| Self::over(&key))
    }

    fn over(key: &[u8; KEY_LEN]) -> Self {
        Self {
            cipher: XChaCha20Poly1305::new(key.into()),
        }
    }

    /// Encrypt `plain` under the instance key, returning `nonce || ciphertext+tag`.
    ///
    /// A fresh 192-bit nonce is drawn from the OS CSPRNG per call and prepended,
    /// so two encryptions of the same plaintext produce different blobs.
    ///
    /// # Errors
    /// [`CryptoError::Encryption`] only if the AEAD rejects the plaintext —
    /// unreachable for inputs within the XChaCha20-Poly1305 size bound.
    pub fn encrypt(&self, plain: &[u8]) -> Result<Vec<u8>, CryptoError> {
        let nonce = XChaCha20Poly1305::generate_nonce(&mut OsRng);
        self.cipher
            .encrypt(&nonce, plain)
            .map_err(|_aead| CryptoError::Encryption)
            .map(|ciphertext| {
                let mut blob = Vec::with_capacity(NONCE_LEN.saturating_add(ciphertext.len()));
                blob.extend_from_slice(nonce.as_slice());
                blob.extend_from_slice(&ciphertext);
                blob
            })
    }

    /// Decrypt a `nonce || ciphertext+tag` blob produced by [`Self::encrypt`].
    ///
    /// # Errors
    /// [`CryptoError::CiphertextTooShort`] if the blob is shorter than the
    /// prepended nonce; [`CryptoError::Decryption`] if authentication fails
    /// (tampered, truncated, or wrong-key ciphertext).
    pub fn decrypt(&self, cipher: &[u8]) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
        if cipher.len() < NONCE_LEN {
            return Err(CryptoError::CiphertextTooShort {
                found: cipher.len(),
                minimum: NONCE_LEN,
            });
        }
        let (nonce, sealed) = cipher.split_at(NONCE_LEN);
        self.cipher
            .decrypt(XNonce::from_slice(nonce), sealed)
            .map(Zeroizing::new)
            .map_err(|_aead| CryptoError::Decryption)
    }
}

fn read_or_create_key(path: &Path) -> Result<Zeroizing<[u8; KEY_LEN]>, CryptoError> {
    read_key(path).and_then(|key| key.map_or_else(|| generate_key(path), Ok))
}

fn read_existing_key(path: &Path) -> Result<Zeroizing<[u8; KEY_LEN]>, CryptoError> {
    read_key(path)
        .and_then(|key| key.ok_or_else(|| key_io(path, io::Error::from(io::ErrorKind::NotFound))))
}

// `None` while no key file exists.
fn read_key(path: &Path) -> Result<Option<Zeroizing<[u8; KEY_LEN]>>, CryptoError> {
    match fs::read(path).map(Zeroizing::new) {
        Ok(bytes) => <[u8; KEY_LEN]>::try_from(bytes.as_slice())
            .map(|key| Some(Zeroizing::new(key)))
            .map_err(|_len| CryptoError::MalformedKey {
                path: path.display().to_string(),
                expected: KEY_LEN,
                found: bytes.len(),
            }),
        Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(key_io(path, source)),
    }
}

fn generate_key(path: &Path) -> Result<Zeroizing<[u8; KEY_LEN]>, CryptoError> {
    use chacha20poly1305::aead::rand_core::RngCore as _;

    let mut key = Zeroizing::new([0_u8; KEY_LEN]);
    OsRng.fill_bytes(&mut *key);
    match secret_file::create(path, &*key).map_err(|source| key_io(path, source))? {
        Created::Written => Ok(key),
        Created::TargetAppeared => read_existing_key(path),
    }
}

fn key_io(path: &Path, source: io::Error) -> CryptoError {
    CryptoError::KeyIo {
        path: path.display().to_string(),
        source,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::ErrorKind;
    use std::path::Path;
    use std::sync::Barrier;
    use std::thread;

    use tempfile::TempDir;

    use super::{CryptoError, Encryptor, KEY_FILE_NAME, KEY_LEN, NONCE_LEN};

    const PLAINTEXT: &[u8] = b"qbittorrent-password: hunter2";

    fn encryptor_in(dir: &Path) -> Encryptor {
        Encryptor::load(dir).expect("load encryptor")
    }

    #[test]
    fn round_trip_returns_original() {
        let dir = TempDir::new().expect("tempdir");
        let enc = encryptor_in(dir.path());
        let blob = enc.encrypt(PLAINTEXT).expect("encrypt");
        let recovered = enc.decrypt(&blob).expect("decrypt");
        assert_eq!(PLAINTEXT, recovered.as_slice());
    }

    #[test]
    fn tampering_with_a_ciphertext_byte_fails_decryption() {
        let dir = TempDir::new().expect("tempdir");
        let enc = encryptor_in(dir.path());
        let mut blob = enc.encrypt(PLAINTEXT).expect("encrypt");
        let last = blob.len().checked_sub(1).expect("non-empty blob");
        blob[last] ^= 0x01;
        assert!(matches!(enc.decrypt(&blob), Err(CryptoError::Decryption)));
    }

    #[test]
    fn two_encrypts_of_the_same_plaintext_use_distinct_nonces() {
        let dir = TempDir::new().expect("tempdir");
        let enc = encryptor_in(dir.path());
        let first = enc.encrypt(PLAINTEXT).expect("encrypt first");
        let second = enc.encrypt(PLAINTEXT).expect("encrypt second");
        assert_ne!(
            first[..NONCE_LEN],
            second[..NONCE_LEN],
            "nonces must not collide"
        );
        assert_ne!(first, second, "blobs must differ");
    }

    #[test]
    fn first_run_generates_a_key_file() {
        let dir = TempDir::new().expect("tempdir");
        let key_path = dir.path().join(KEY_FILE_NAME);
        assert!(!key_path.exists());
        let _enc = encryptor_in(dir.path());
        let written = fs::read(&key_path).expect("key file written");
        assert_eq!(KEY_LEN, written.len());
    }

    #[test]
    fn second_run_reuses_the_existing_key() {
        let dir = TempDir::new().expect("tempdir");
        let blob = encryptor_in(dir.path())
            .encrypt(PLAINTEXT)
            .expect("encrypt");
        let recovered = encryptor_in(dir.path()).decrypt(&blob).expect("decrypt");
        assert_eq!(PLAINTEXT, recovered.as_slice());
    }

    #[test]
    fn an_existing_key_is_bound_and_an_absent_one_is_an_error_that_creates_none() {
        let dir = TempDir::new().expect("tempdir");
        let key_path = dir.path().join(KEY_FILE_NAME);
        let absent = Encryptor::load_existing(dir.path()).err();
        assert!(
            matches!(
                &absent,
                Some(CryptoError::KeyIo { path, source })
                    if *path == key_path.display().to_string()
                        && source.kind() == ErrorKind::NotFound
            ),
            "an absent key is an error naming its path: {absent:?}",
        );
        assert!(!key_path.exists(), "no key is created");

        let blob = encryptor_in(dir.path())
            .encrypt(PLAINTEXT)
            .expect("encrypt");
        let bound = Encryptor::load_existing(dir.path()).expect("the existing key");
        assert_eq!(
            PLAINTEXT,
            bound.decrypt(&blob).expect("decrypt").as_slice(),
            "the key the first run made decrypts its secrets",
        );
    }

    #[test]
    fn starts_at_the_same_time_share_one_key() {
        for _ in 0..20 {
            let dir = TempDir::new().expect("tempdir");
            let together = Barrier::new(4);
            let start = || {
                together.wait();
                encryptor_in(dir.path())
                    .encrypt(PLAINTEXT)
                    .expect("encrypt")
            };
            let blobs = thread::scope(|scope| {
                [(); 4]
                    .map(|()| scope.spawn(start))
                    .map(|started| started.join().expect("a start"))
            });

            let next = Encryptor::load_existing(dir.path()).expect("the key they left");
            for blob in &blobs {
                assert_eq!(
                    PLAINTEXT,
                    next.decrypt(blob)
                        .expect("the next start reads what each of them stored")
                        .as_slice(),
                );
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_key_linked_to_a_place_that_is_gone_is_an_error_and_keeps_its_link() {
        let dir = TempDir::new().expect("tempdir");
        let key_path = dir.path().join(KEY_FILE_NAME);
        let place = dir.path().join("not-mounted/key");
        std::os::unix::fs::symlink(&place, &key_path).expect("a link");

        let loaded = Encryptor::load(dir.path()).err();

        assert!(
            matches!(
                &loaded,
                Some(CryptoError::KeyIo { source, .. }) if source.kind() == ErrorKind::NotFound
            ),
            "the key's place is not there: {loaded:?}",
        );
        assert_eq!(place, fs::read_link(&key_path).expect("the link stays"));
    }

    #[test]
    fn malformed_key_yields_typed_error_not_panic() {
        let dir = TempDir::new().expect("tempdir");
        let key_path = dir.path().join(KEY_FILE_NAME);
        fs::write(&key_path, b"too-short").expect("write short key");
        assert!(matches!(
            Encryptor::load(dir.path()),
            Err(CryptoError::MalformedKey {
                found: 9,
                expected: KEY_LEN,
                ..
            })
        ));
    }

    #[test]
    fn blob_shorter_than_nonce_is_rejected() {
        let dir = TempDir::new().expect("tempdir");
        let enc = encryptor_in(dir.path());
        let short = vec![0_u8; NONCE_LEN - 1];
        assert!(matches!(
            enc.decrypt(&short),
            Err(CryptoError::CiphertextTooShort { found, minimum })
                if found == NONCE_LEN - 1 && minimum == NONCE_LEN
        ));
    }

    #[cfg(unix)]
    #[test]
    fn generated_key_file_is_owner_only() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = TempDir::new().expect("tempdir");
        let _enc = encryptor_in(dir.path());
        let meta = fs::metadata(dir.path().join(KEY_FILE_NAME)).expect("key metadata");
        assert_eq!(0o600, meta.permissions().mode() & 0o777);
    }
}
