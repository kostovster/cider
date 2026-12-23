//! Quality-profile persistence — the editable grab/upgrade policy, with full
//! CRUD.
//!
//! An unrecognised stored value
//! yields [`StorageError::MalformedData`].
//!
//! A fresh database is seeded with one default profile per media type, so [`QualityProfileRepo::list`] is never
//! empty on a fresh install.

use jiff::Timestamp;
use std::collections::{BTreeSet, HashMap};

use cider_core::{MediaType, ProfileLanguage, QualityProfile, QualityTier};

use super::convert::{datetime_to_unix, unix_to_datetime};
use crate::error::StorageError;
use crate::pool::Pool;

/// A persisted quality profile = its surrogate key plus the domain profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QualityProfileRecord {
    /// Surrogate primary key (the `movies.quality_profile_id` target).
    pub id: i64,
    /// The editable policy.
    pub profile: QualityProfile,
    pub created_at: Timestamp,
}

/// Input to [`QualityProfileRepo::create`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewQualityProfile {
    /// The editable policy.
    pub profile: QualityProfile,
    pub created_at: Timestamp,
}

/// Full replacement for [`QualityProfileRepo::update`] (PUT semantics): the
/// stored policy is replaced wholesale. `created_at` is immutable, so it is
/// not part of the update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QualityProfileUpdate {
    /// The new policy to store.
    pub profile: QualityProfile,
}

/// How many library rows reference a quality profile, split by media type.
///
/// Every referencing table (`movies`, `series`, `artists`) carries a
/// `NOT NULL` `quality_profile_id` FK that `RESTRICT`s on delete, so a profile
/// with any references cannot be dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ProfileReferenceCounts {
    /// Movies pointing at the profile.
    pub movies: i64,
    /// Series pointing at the profile.
    pub series: i64,
    /// Artists pointing at the profile.
    pub artists: i64,
}

impl ProfileReferenceCounts {
    /// Whether any library row references the profile.
    #[must_use]
    pub const fn any(&self) -> bool {
        self.movies + self.series + self.artists > 0
    }
}

struct QualityProfileRow {
    id: i64,
    name: String,
    media_type: String,
    allowed: String,
    preferred_order: String,
    upgrade_allowed: bool,
    cutoff: String,
    language: String,
    created_at: i64,
}

struct EncodedProfile {
    name: String,
    media_type: String,
    allowed: String,
    preferred_order: String,
    upgrade_allowed: bool,
    cutoff: String,
    language: &'static str,
}

/// Persistence for the `quality_profiles` table.
pub struct QualityProfileRepo<'a> {
    pool: &'a Pool,
}

impl<'a> QualityProfileRepo<'a> {
    #[must_use]
    pub const fn new(pool: &'a Pool) -> Self {
        Self { pool }
    }

    /// Insert a quality profile and return the stored row.
    ///
    /// # Errors
    /// [`StorageError::Json`] if the tier ladder cannot be serialised,
    /// [`StorageError::MalformedData`] if a read-back row is inconsistent, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn create(
        &self,
        profile: &NewQualityProfile,
    ) -> Result<QualityProfileRecord, StorageError> {
        let encoded = Self::encode(&profile.profile)?;
        let created_at = datetime_to_unix(profile.created_at);
        let row = sqlx::query_as!(
            QualityProfileRow,
            r#"INSERT INTO quality_profiles
                   (name, media_type, allowed, preferred_order, upgrade_allowed,
                    cutoff, language, created_at)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
               RETURNING
                   id AS "id!: i64",
                   name,
                   media_type,
                   allowed,
                   preferred_order,
                   upgrade_allowed AS "upgrade_allowed!: bool",
                   cutoff,
                   language,
                   created_at AS "created_at!: i64""#,
            encoded.name,
            encoded.media_type,
            encoded.allowed,
            encoded.preferred_order,
            encoded.upgrade_allowed,
            encoded.cutoff,
            encoded.language,
            created_at,
        )
        .fetch_one(self.pool.write())
        .await?;
        Self::decode_row(row)
    }

    /// Fetch a quality profile by id, or `None` if absent.
    ///
    /// # Errors
    /// [`StorageError::Json`] / [`StorageError::MalformedData`] on a decode
    /// failure, or [`StorageError::Query`] on a query failure.
    pub async fn by_id(&self, id: i64) -> Result<Option<QualityProfileRecord>, StorageError> {
        let row = sqlx::query_as!(
            QualityProfileRow,
            r#"SELECT
                   id AS "id!: i64",
                   name,
                   media_type,
                   allowed,
                   preferred_order,
                   upgrade_allowed AS "upgrade_allowed!: bool",
                   cutoff,
                   language,
                   created_at AS "created_at!: i64"
               FROM quality_profiles WHERE id = ?1"#,
            id,
        )
        .fetch_optional(self.pool.read())
        .await?;
        row.map(Self::decode_row).transpose()
    }

    /// List every quality profile, oldest first then by id.
    ///
    /// # Errors
    /// [`StorageError::Json`] / [`StorageError::MalformedData`] on a decode
    /// failure, or [`StorageError::Query`] on a query failure.
    pub async fn list(&self) -> Result<Vec<QualityProfileRecord>, StorageError> {
        let rows = sqlx::query_as!(
            QualityProfileRow,
            r#"SELECT
                   id AS "id!: i64",
                   name,
                   media_type,
                   allowed,
                   preferred_order,
                   upgrade_allowed AS "upgrade_allowed!: bool",
                   cutoff,
                   language,
                   created_at AS "created_at!: i64"
               FROM quality_profiles ORDER BY created_at, id"#,
        )
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter().map(Self::decode_row).collect()
    }

    /// The id of the oldest profile of `media_type`, or `None` when it has none.
    ///
    /// # Errors
    /// [`StorageError::Json`] / [`StorageError::MalformedData`] on a decode
    /// failure, or [`StorageError::Query`] on a query failure.
    pub async fn default_for(&self, media_type: MediaType) -> Result<Option<i64>, StorageError> {
        self.list().await.map(|records| {
            records
                .into_iter()
                .find(|record| record.profile.media_type == media_type)
                .map(|record| record.id)
        })
    }

    /// Replace a profile's policy wholesale and return the stored row, or
    /// `None` if no row has `id`.
    ///
    /// # Errors
    /// [`StorageError::Json`] if the tier ladder cannot be serialised,
    /// [`StorageError::MalformedData`] if a read-back row is inconsistent, or
    /// [`StorageError::Query`] on a query failure.
    pub async fn update(
        &self,
        id: i64,
        update: &QualityProfileUpdate,
    ) -> Result<Option<QualityProfileRecord>, StorageError> {
        let encoded = Self::encode(&update.profile)?;
        let row = sqlx::query_as!(
            QualityProfileRow,
            r#"UPDATE quality_profiles
                   SET name = ?2, media_type = ?3, allowed = ?4,
                       preferred_order = ?5, upgrade_allowed = ?6, cutoff = ?7,
                       language = ?8
                 WHERE id = ?1
               RETURNING
                   id AS "id!: i64",
                   name,
                   media_type,
                   allowed,
                   preferred_order,
                   upgrade_allowed AS "upgrade_allowed!: bool",
                   cutoff,
                   language,
                   created_at AS "created_at!: i64""#,
            id,
            encoded.name,
            encoded.media_type,
            encoded.allowed,
            encoded.preferred_order,
            encoded.upgrade_allowed,
            encoded.cutoff,
            encoded.language,
        )
        .fetch_optional(self.pool.write())
        .await?;
        row.map(Self::decode_row).transpose()
    }

    /// How many movies, series and artists use each profile, by profile id; a
    /// profile no title uses has no entry.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn title_counts(&self) -> Result<HashMap<i64, u64>, StorageError> {
        let rows = sqlx::query_as::<_, (i64, i64)>(
            "SELECT quality_profile_id AS profile_id, COUNT(*) AS titles FROM ( \
                 SELECT quality_profile_id FROM movies \
                 UNION ALL SELECT quality_profile_id FROM series \
                 UNION ALL SELECT quality_profile_id FROM artists \
             ) GROUP BY quality_profile_id",
        )
        .fetch_all(self.pool.read())
        .await?;
        rows.into_iter()
            .map(|(profile_id, titles)| {
                Ok((
                    profile_id,
                    u64::try_from(titles).map_err(StorageError::decode)?,
                ))
            })
            .collect()
    }

    /// Count the library rows (movies / series / artists) referencing `id`.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure.
    pub async fn count_references(&self, id: i64) -> Result<ProfileReferenceCounts, StorageError> {
        let movies = sqlx::query_scalar!(
            r#"SELECT count(*) AS "count!: i64" FROM movies WHERE quality_profile_id = ?1"#,
            id,
        )
        .fetch_one(self.pool.read())
        .await?;
        let series = sqlx::query_scalar!(
            r#"SELECT count(*) AS "count!: i64" FROM series WHERE quality_profile_id = ?1"#,
            id,
        )
        .fetch_one(self.pool.read())
        .await?;
        let artists = sqlx::query_scalar!(
            r#"SELECT count(*) AS "count!: i64" FROM artists WHERE quality_profile_id = ?1"#,
            id,
        )
        .fetch_one(self.pool.read())
        .await?;
        Ok(ProfileReferenceCounts {
            movies,
            series,
            artists,
        })
    }

    /// Delete a quality profile by id.
    ///
    /// The `quality_profile_id` FK on `movies` / `series` / `artists` RESTRICTs
    /// on delete, so a referenced profile is never dropped out from under its
    /// rows.
    ///
    /// # Errors
    /// [`StorageError::Query`] on a query failure (including the FK restrict).
    pub async fn delete(&self, id: i64) -> Result<(), StorageError> {
        sqlx::query!("DELETE FROM quality_profiles WHERE id = ?1", id)
            .execute(self.pool.write())
            .await?;
        Ok(())
    }

    fn encode(profile: &QualityProfile) -> Result<EncodedProfile, StorageError> {
        Ok(EncodedProfile {
            name: profile.name.clone(),
            media_type: profile.media_type.as_str().to_owned(),
            allowed: serde_json::to_string(&profile.allowed)?,
            preferred_order: serde_json::to_string(&profile.preferred_order)?,
            upgrade_allowed: profile.upgrade_allowed,
            cutoff: serde_json::to_string(&profile.cutoff)?,
            language: profile.language.as_str(),
        })
    }

    fn decode_row(row: QualityProfileRow) -> Result<QualityProfileRecord, StorageError> {
        let media_type = MediaType::parse(&row.media_type).ok_or_else(|| {
            StorageError::MalformedData(format!("unknown media_type {:?}", row.media_type))
        })?;
        let allowed: BTreeSet<QualityTier> = serde_json::from_str(&row.allowed)?;
        let preferred_order: Vec<QualityTier> = serde_json::from_str(&row.preferred_order)?;
        let cutoff: QualityTier = serde_json::from_str(&row.cutoff)?;
        let language = ProfileLanguage::parse(&row.language).ok_or_else(|| {
            StorageError::MalformedData(format!("unknown language {:?}", row.language))
        })?;
        Ok(QualityProfileRecord {
            id: row.id,
            profile: QualityProfile {
                name: row.name,
                media_type,
                allowed,
                preferred_order,
                upgrade_allowed: row.upgrade_allowed,
                cutoff,
                language,
            },
            created_at: unix_to_datetime(row.created_at, "created_at")?,
        })
    }
}

#[cfg(test)]
mod test;
