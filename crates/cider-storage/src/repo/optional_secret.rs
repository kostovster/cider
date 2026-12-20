use cider_common::crypto::{CryptoError, Encryptor};

use crate::error::StorageError;

/// Encrypt an optional plaintext secret into its stored blob; `None` stays
/// `None`.
///
/// # Errors
/// [`StorageError::Crypto`] if encryption fails.
pub fn encrypt(
    encryptor: &Encryptor,
    plain: Option<&str>,
) -> Result<Option<Vec<u8>>, StorageError> {
    plain
        .map(|p| encryptor.encrypt(p.as_bytes()))
        .transpose()
        .map_err(StorageError::from)
}

/// Decrypt an optional stored blob back into its plaintext secret; `None`
/// stays `None`.
///
/// # Errors
/// [`StorageError::Crypto`] carrying the decryption failure, or carrying
/// [`CryptoError::Decryption`] when the decrypted bytes are not UTF-8.
pub fn decrypt(
    encryptor: &Encryptor,
    blob: Option<Vec<u8>>,
) -> Result<Option<String>, StorageError> {
    blob.map(|bytes| {
        encryptor.decrypt(&bytes).and_then(|plain| {
            String::from_utf8(plain.to_vec()).map_err(|_utf8| CryptoError::Decryption)
        })
    })
    .transpose()
    .map_err(StorageError::from)
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use cider_common::crypto::{CryptoError, Encryptor};
    use tempfile::TempDir;

    use crate::error::StorageError;

    use super::{decrypt, encrypt};

    #[test]
    fn a_secret_round_trips_through_its_stored_blob() {
        let (encryptor, _dir) = encryptor();

        let blob = encrypt(&encryptor, Some("api-secret")).expect("the secret encrypts");
        let plain = decrypt(&encryptor, blob).expect("the blob decrypts");

        assert_eq!(
            Some("api-secret".to_owned()),
            plain,
            "a stored secret decrypts back to the plaintext it was saved from",
        );
    }

    #[test]
    fn no_secret_stores_no_blob_and_no_blob_reads_as_no_secret() {
        let (encryptor, _dir) = encryptor();

        let blob = encrypt(&encryptor, None).expect("None encrypts");
        let plain = decrypt(&encryptor, None).expect("None decrypts");

        assert_eq!(
            (None, None),
            (blob, plain),
            "no secret stores no blob, and no blob reads back as no secret",
        );
    }

    #[test]
    fn a_blob_that_fails_authentication_is_a_decryption_error() {
        let (encryptor, _dir) = encryptor();

        let read = decrypt(&encryptor, Some(vec![0; 64]));

        assert!(
            matches!(
                read,
                Err(StorageError::Crypto {
                    source: CryptoError::Decryption
                })
            ),
            "a blob that fails authentication reads as a decryption error, got {read:?}",
        );
    }

    #[test]
    fn a_blob_that_decrypts_to_non_utf8_bytes_is_a_decryption_error() {
        let (encryptor, _dir) = encryptor();
        let blob = encryptor
            .encrypt(&[0xff, 0xfe])
            .expect("the non-UTF-8 bytes encrypt");

        let read = decrypt(&encryptor, Some(blob));

        assert!(
            matches!(
                read,
                Err(StorageError::Crypto {
                    source: CryptoError::Decryption
                })
            ),
            "a blob that decrypts to bytes that are not UTF-8 reads as a decryption error, \
             got {read:?}",
        );
    }

    fn encryptor() -> (Encryptor, TempDir) {
        let dir = TempDir::new().expect("a temp dir is created");
        let encryptor = Encryptor::load(dir.path()).expect("the instance key loads");
        (encryptor, dir)
    }
}
