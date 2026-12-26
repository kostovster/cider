//! Storage-layer error types.

use std::io;
use std::path::PathBuf;

use cider_common::error::CiderError;
use thiserror::Error;

#[cfg(feature = "crypto")]
use crate::repo::SlskdHalf;

/// Errors raised by [`crate::pool::Pool`] and migration runs.
#[derive(Debug, Error)]
pub enum StorageError {
    /// Pool initialisation failed (DB file unreachable, PRAGMA rejection).
    #[error("pool init: {0}")]
    PoolInit(String),

    /// Migration apply failed.
    #[error("migrate: {0}")]
    Migrate(String),

    /// Query failed.
    #[error("query: {source}")]
    Query {
        /// Underlying sqlx error.
        #[from]
        source: sqlx::Error,
    },

    /// What was committed could not be brought onto the disk for good.
    #[error("sync {}: {source}", path.display())]
    MakeDurable {
        /// The file the disk did not sync.
        path: PathBuf,
        /// The underlying I/O error.
        #[source]
        source: io::Error,
    },

    /// A write violated a UNIQUE constraint — the row already exists (e.g. a
    /// duplicate `movies.tmdb_id` or `users.username`). Distinct from the
    /// catch-all [`Self::Query`] so the API can map it to a 409 Conflict
    /// rather than a 500; carries the conflicting entity for the log /
    /// message.
    #[error("already exists: {0}")]
    AlreadyExists(String),

    /// A delete of a download client that still has this many open grabs was
    /// refused, writing nothing. Maps to a 409 Conflict.
    #[error("download client has {0} open grab(s)")]
    OpenGrabs(i64),

    /// An api key create was refused, writing nothing, because its owner was
    /// not an admin account when the key would have been stored.
    #[error("api keys are admin-only: the target account is not an admin")]
    KeyOwnerNotAdmin,

    /// A write that would give one address a second slskd source or download
    /// client was refused, writing nothing.
    #[cfg(feature = "crypto")]
    #[error("The slskd at {url} is already {half}.")]
    SlskdTaken {
        /// The address, as the write named it.
        url: String,
        /// What the slskd there already is.
        half: SlskdHalf,
    },

    /// An slskd that is no download client yet was refused as a source that
    /// names no downloads folder, writing nothing.
    #[cfg(feature = "crypto")]
    #[error(
        "downloads_dir must name where this slskd puts finished downloads: it is added as a \
         download client too"
    )]
    SlskdWithoutFolder,

    /// A user write naming a blank login name was refused, writing nothing.
    #[error("username must not be empty")]
    BlankUsername,

    /// At-rest encryption or decryption of an `_enc` column failed. Carries
    /// the crypto-domain failure mapped at the storage boundary so
    /// `cider-common::crypto` stays free of HTTP coupling.
    #[cfg(feature = "crypto")]
    #[error("crypto: {source}")]
    Crypto {
        /// Underlying crypto error.
        #[from]
        source: cider_common::crypto::CryptoError,
    },

    /// A JSON-encoded column (e.g. an indexer's `categories`, a movie's
    /// `genres`, or a quality profile's tier ladder) failed to (de)serialise.
    #[error("json column: {source}")]
    Json {
        /// Underlying serde_json error.
        #[from]
        source: serde_json::Error,
    },

    /// A stored value violated an invariant the schema cannot express —
    /// e.g. an unrecognised `indexers.auth_kind` discriminator, a row whose
    /// `auth_kind` carries a secret but whose `auth_secret_enc` blob is NULL,
    /// or a row whose `event` / `media_type`
    /// string, `tmdb_id`, `imdb_id`, `*_at` timestamp, or `*_url` cannot be
    /// decoded back into its validated domain type.
    #[error("malformed stored data: {0}")]
    MalformedData(String),

    /// A stored alias of the series is one the alias constructor refuses.
    #[error("malformed stored alias {title:?} of series {series_id}: {source}")]
    DecodeSeriesAlias {
        series_id: i64,
        title: String,
        #[source]
        source: cider_core::SeriesAliasError,
    },
}

impl StorageError {
    pub(crate) fn decode<E>(source: E) -> Self
    where
        E: Into<Box<dyn std::error::Error + Send + Sync>>,
    {
        Self::Query {
            source: sqlx::Error::Decode(source.into()),
        }
    }
}

impl From<StorageError> for CiderError {
    fn from(err: StorageError) -> Self {
        match err {
            StorageError::PoolInit(_)
            | StorageError::Migrate(_)
            | StorageError::Query { .. }
            | StorageError::MakeDurable { .. } => Self::Internal(err.to_string()),
            StorageError::AlreadyExists(_) | StorageError::OpenGrabs(_) => {
                Self::Conflict(err.to_string())
            }
            StorageError::KeyOwnerNotAdmin | StorageError::BlankUsername => {
                Self::BadRequest(err.to_string())
            }
            #[cfg(feature = "crypto")]
            StorageError::SlskdTaken { .. } => Self::Conflict(err.to_string()),
            #[cfg(feature = "crypto")]
            StorageError::SlskdWithoutFolder => Self::BadRequest(err.to_string()),
            #[cfg(feature = "crypto")]
            StorageError::Crypto { .. } => Self::Internal(err.to_string()),
            StorageError::Json { .. }
            | StorageError::MalformedData(_)
            | StorageError::DecodeSeriesAlias { .. } => Self::Internal(err.to_string()),
        }
    }
}

#[cfg(test)]
mod test {
    use cider_common::error::CiderError;

    use super::StorageError;

    #[test]
    fn a_database_that_cannot_open_or_migrate_is_internal_and_names_no_path() {
        const DB_PATH: &str = "/srv/cider/cider.db";
        for failure in [
            StorageError::PoolInit(format!("connect {DB_PATH}: unable to open database file")),
            StorageError::Migrate(format!("migrate {DB_PATH}: no such table: movies")),
        ] {
            let err = CiderError::from(failure);
            assert!(
                matches!(err, CiderError::Internal(_)),
                "a database cider cannot open or migrate is its own 500: {err:?}",
            );
            assert_eq!(
                "internal server error",
                err.public_message(),
                "the wire message is the generic 500 sentence and names no path: {err:?}",
            );
        }
    }
}
