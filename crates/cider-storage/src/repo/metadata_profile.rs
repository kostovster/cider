//! Metadata-profile persistence — the music-library policy that decides which
//! release types cider tracks for an artist.
//!
//! A fresh database is seeded with four profiles, one of them the default.

use cider_core::{MetadataProfile, MetadataProfileKind, ReleaseType};
use jiff::Timestamp;

use super::convert::{datetime_to_unix, unix_to_datetime};
use crate::error::StorageError;
use crate::pool::Pool;

/// Input to [`MetadataProfileRepo::create`]. Carries everything but the
/// surrogate key, which the database assigns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewMetadataProfile {
    /// Operator-chosen display name.
    pub name: String,
    /// The built-in policy template this profile follows.
    pub kind: MetadataProfileKind,
    /// The release types this profile tracks.
    pub allowed_release_types: Vec<ReleaseType>,
    /// Creation time.
    pub created_at: Timestamp,
}

struct MetadataProfileRow {
    id: i64,
    name: String,
    kind: String,
    allowed_release_types: String,
    is_default: bool,
    created_at: i64,
}

/// Persistence for the `metadata_profiles` table.
pub struct MetadataProfileRepo<'a> {
    pool: &'a Pool,
}

impl<'a> MetadataProfileRepo<'a> {
    /// Bind a repo to `pool`.
    #[must_use]
    pub const fn new(pool: &'a Pool) -> Self {
        Self { pool }
    }

    /// Insert a metadata profile, never the default, and return the stored
    /// row.
    ///
    /// # Errors
    /// [`StorageError::Json`] if the allowed set cannot be serialised,
    /// [`StorageError::MalformedData`] if a read-back row is inconsistent, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn create(
        &self,
        profile: &NewMetadataProfile,
    ) -> Result<MetadataProfile, StorageError> {
        let kind = profile.kind.as_str();
        let allowed = serde_json::to_string(&profile.allowed_release_types)?;
        let created_at = datetime_to_unix(profile.created_at);
        let row = sqlx::query_as!(
            MetadataProfileRow,
            r#"INSERT INTO metadata_profiles (name, kind, allowed_release_types, created_at)
               VALUES (?1, ?2, ?3, ?4)
               RETURNING
                   id AS "id!: i64",
                   name,
                   kind,
                   allowed_release_types,
                   is_default AS "is_default!: bool",
                   created_at AS "created_at!: i64""#,
            profile.name,
            kind,
            allowed,
            created_at,
        )
        .fetch_one(self.pool.write())
        .await?;
        Self::decode_row(row)
    }

    /// Fetch a metadata profile by id, or `None` if absent.
    ///
    /// # Errors
    /// [`StorageError::Json`] / [`StorageError::MalformedData`] on a decode
    /// failure, or [`StorageError::Query`] on a query failure.
    pub async fn by_id(&self, id: i64) -> Result<Option<MetadataProfile>, StorageError> {
        let row = sqlx::query_as!(
            MetadataProfileRow,
            r#"SELECT
                   id AS "id!: i64",
                   name,
                   kind,
                   allowed_release_types,
                   is_default AS "is_default!: bool",
                   created_at AS "created_at!: i64"
               FROM metadata_profiles WHERE id = ?1"#,
            id,
        )
        .fetch_optional(self.pool.read())
        .await?;
        row.map(Self::decode_row).transpose()
    }

    /// The default metadata profile, the one an add takes when none is named.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] when no profile is the default or a row
    /// cannot be decoded, [`StorageError::Json`] on a decode failure, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn default_profile(&self) -> Result<MetadataProfile, StorageError> {
        self.list()
            .await?
            .into_iter()
            .find(|profile| profile.is_default)
            .ok_or_else(|| {
                StorageError::MalformedData("no metadata profile is the default".to_owned())
            })
    }

    /// List every metadata profile, oldest first then by id.
    ///
    /// # Errors
    /// [`StorageError::Json`] / [`StorageError::MalformedData`] on a decode
    /// failure, or [`StorageError::Query`] on a query failure.
    pub async fn list(&self) -> Result<Vec<MetadataProfile>, StorageError> {
        let rows = sqlx::query_as!(
            MetadataProfileRow,
            r#"SELECT
                   id AS "id!: i64",
                   name,
                   kind,
                   allowed_release_types,
                   is_default AS "is_default!: bool",
                   created_at AS "created_at!: i64"
               FROM metadata_profiles ORDER BY created_at, id"#,
        )
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(Self::decode_row).collect()
    }

    /// Replace a profile's policy wholesale and return the stored row, or
    /// `None` if no row has `id`. `created_at` and `is_default` are not
    /// editable, so the supplied profile's are ignored.
    ///
    /// # Errors
    /// [`StorageError::Json`] if the allowed set cannot be serialised,
    /// [`StorageError::MalformedData`] if a read-back row is inconsistent, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn update(
        &self,
        id: i64,
        profile: &MetadataProfile,
    ) -> Result<Option<MetadataProfile>, StorageError> {
        let kind = profile.kind.as_str();
        let allowed = serde_json::to_string(&profile.allowed_release_types)?;
        let row = sqlx::query_as!(
            MetadataProfileRow,
            r#"UPDATE metadata_profiles
                   SET name = ?2, kind = ?3, allowed_release_types = ?4
                 WHERE id = ?1
               RETURNING
                   id AS "id!: i64",
                   name,
                   kind,
                   allowed_release_types,
                   is_default AS "is_default!: bool",
                   created_at AS "created_at!: i64""#,
            id,
            profile.name,
            kind,
            allowed,
        )
        .fetch_optional(self.pool.write())
        .await?;
        row.map(Self::decode_row).transpose()
    }

    /// Delete a metadata profile by id.
    ///
    /// An artist referencing the profile makes the delete fail with a
    /// foreign-key [`StorageError::Query`] (the `metadata_profile_id` FK
    /// RESTRICTs), so a profile in use is never dropped out from under its
    /// artists.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure (including the FK restrict).
    pub async fn delete(&self, id: i64) -> Result<(), StorageError> {
        sqlx::query!("DELETE FROM metadata_profiles WHERE id = ?1", id)
            .execute(self.pool.write())
            .await?;
        Ok(())
    }

    fn decode_row(row: MetadataProfileRow) -> Result<MetadataProfile, StorageError> {
        let kind = MetadataProfileKind::parse(&row.kind).ok_or_else(|| {
            StorageError::MalformedData(format!("unknown metadata_profile kind {:?}", row.kind))
        })?;
        let allowed_release_types: Vec<ReleaseType> =
            serde_json::from_str(&row.allowed_release_types)?;
        Ok(MetadataProfile {
            id: row.id,
            name: row.name,
            kind,
            allowed_release_types,
            is_default: row.is_default,
            created_at: unix_to_datetime(row.created_at, "created_at")?,
        })
    }
}
