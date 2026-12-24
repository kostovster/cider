//! `/api/quality-profiles` — editable grab/upgrade policy CRUD.
//!
//! `media_type` is a [`LibraryMediaView`], so a body naming another library
//! fails its decoding (a `400`); the tier fields carry the cider-core
//! `QualityTier` variant names, and `language` is the [`ProfileLanguage`]
//! string (`any` or an ISO 639-1 code).

use std::collections::{BTreeSet, HashMap};

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::get;
use cider_common::api::AppJson;
use cider_common::error::CiderError;
use cider_core::{MediaType, ProfileLanguage, QualityProfile, QualityTier};
use cider_storage::{
    NewQualityProfile, ProfileReferenceCounts, QualityProfileRecord, QualityProfileUpdate, Storage,
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::config_routes::time;
use crate::library_media::LibraryMediaView;
use crate::operator_routes::OperatorRoutes;

const ROUTE_QUALITY_PROFILES: &str = "/api/quality-profiles";
const ROUTE_QUALITY_PROFILE_BY_ID: &str = "/api/quality-profiles/{id}";

fn validate_profile_policy(profile: &QualityProfile) -> Result<(), CiderError> {
    // An empty `allowed` would silently stop all acquisition for the media type.
    if profile.allowed.is_empty() {
        return Err(CiderError::BadRequest(
            "allowed must list at least one quality tier".to_owned(),
        ));
    }
    if !profile.allowed.contains(&profile.cutoff) {
        return Err(CiderError::BadRequest(format!(
            "cutoff `{}` must be one of the allowed tiers",
            profile.cutoff.as_str()
        )));
    }
    let ladder = QualityTier::ladder_for(profile.media_type);
    let out_of_ladder = profile
        .allowed
        .iter()
        .chain(profile.preferred_order.iter())
        .chain(std::iter::once(&profile.cutoff))
        .find(|tier| !ladder.contains(tier));
    if let Some(tier) = out_of_ladder {
        return Err(CiderError::BadRequest(format!(
            "tier `{}` is not in the {} quality ladder",
            tier.as_str(),
            profile.media_type.as_str()
        )));
    }
    // preferred_order ranks candidates the scorer may pick, so a tier absent
    // from `allowed` in it is an inconsistent policy a hand-crafted body could
    // otherwise store (the UI always derives it from the selection).
    if let Some(tier) = profile
        .preferred_order
        .iter()
        .find(|tier| !profile.allowed.contains(tier))
    {
        return Err(CiderError::BadRequest(format!(
            "preferred_order tier `{}` is not one of the allowed tiers",
            tier.as_str()
        )));
    }
    // A music name reads as a language it is not in (`[Japanese Edition]`), so a
    // music profile admits any.
    if profile.media_type == MediaType::Music && profile.language != ProfileLanguage::Any {
        return Err(CiderError::BadRequest(format!(
            "a music profile admits any language, got `{}`",
            profile.language.as_str()
        )));
    }
    if profile.media_type == MediaType::Music && profile.upgrade_allowed {
        return Err(CiderError::BadRequest(
            "a music profile allows no upgrades: no search looks for a better copy, and a better \
             copy of the same track replaces the recorded one only when a download brings it or \
             a library scan finds it"
                .to_owned(),
        ));
    }
    // So the stored order is the order the search ranks by.
    if let Some(pair) = profile
        .preferred_order
        .windows(2)
        .find(|pair| pair[0].is_last_resort() && !pair[1].is_last_resort())
    {
        return Err(CiderError::BadRequest(format!(
            "preferred_order must list the last-resort tier `{}` after `{}`",
            pair[0].as_str(),
            pair[1].as_str()
        )));
    }
    Ok(())
}

/// The ids of the three seeded quality profiles (movies / tv / music).
///
/// They may be edited but not deleted.
pub const SEEDED_PROFILE_IDS: [i64; 3] = [1, 2, 3];

/// Whether `id` names one of the three seeded quality profiles.
pub fn is_seeded_profile(id: i64) -> bool {
    SEEDED_PROFILE_IDS.contains(&id)
}

/// The editable policy on the wire — the cider-core `QualityProfile` fields
/// plus the storage surrogate key and creation time on the read path.
///
/// The tier fields keep the cider-core `QualityTier` serde representation (the
/// variant name, e.g. `WebDl1080p`), the same form storage persists.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct QualityProfileView {
    /// Surrogate primary key.
    pub id: i64,
    /// Operator-chosen display name.
    pub name: String,
    /// Which library this profile applies to.
    pub media_type: LibraryMediaView,
    /// Tiers eligible for grabbing.
    #[schema(value_type = Vec<String>)]
    pub allowed: BTreeSet<QualityTier>,
    /// Preference order, best → worst.
    #[schema(value_type = Vec<String>)]
    pub preferred_order: Vec<QualityTier>,
    /// Whether cider searches daily for a copy this profile ranks above a
    /// movie's or episode's best file, until a file meets `cutoff`, and
    /// replaces the held files with one; never on for a music profile.
    pub upgrade_allowed: bool,
    /// Stop upgrading once a release at this tier exists.
    #[schema(value_type = String)]
    pub cutoff: QualityTier,
    /// The release language the profile admits: `any`, or the lowercase ISO
    /// 639-1 code of one supported language (for example `en`), which admits a
    /// release stating that language or the title's original language. A music
    /// profile is always `any`.
    #[schema(value_type = String)]
    pub language: ProfileLanguage,
    /// Whether this is one of the three seeded profiles (which can be edited but
    /// not deleted).
    pub seeded: bool,
    /// Creation time, Unix seconds.
    pub created_at: i64,
    /// How many movies, series and artists use this profile.
    pub title_count: u64,
}

impl QualityProfileView {
    fn new(record: QualityProfileRecord, title_count: u64) -> Self {
        Self {
            id: record.id,
            name: record.profile.name,
            media_type: record.profile.media_type.into(),
            allowed: record.profile.allowed,
            preferred_order: record.profile.preferred_order,
            upgrade_allowed: record.profile.upgrade_allowed,
            cutoff: record.profile.cutoff,
            language: record.profile.language,
            seeded: is_seeded_profile(record.id),
            created_at: record.created_at.as_second(),
            title_count,
        }
    }
}

// A profile no title uses has no entry in the counts.
fn view_counted(record: QualityProfileRecord, counts: &HashMap<i64, u64>) -> QualityProfileView {
    let count = counts.get(&record.id).copied().unwrap_or(0);
    QualityProfileView::new(record, count)
}

async fn view_of(
    storage: &Storage,
    record: QualityProfileRecord,
) -> Result<QualityProfileView, CiderError> {
    let counts = storage.quality_profiles().title_counts().await?;
    Ok(view_counted(record, &counts))
}

/// Create / replace body for a quality profile. PUT-shaped: the whole policy is
/// supplied (storage replaces it wholesale on update).
#[derive(Debug, Deserialize, ToSchema)]
pub struct QualityProfileRequest {
    /// Operator-chosen display name.
    pub name: String,
    /// Which library this profile applies to.
    pub media_type: LibraryMediaView,
    /// Tiers eligible for grabbing.
    #[schema(value_type = Vec<String>)]
    pub allowed: BTreeSet<QualityTier>,
    /// Preference order, best → worst.
    #[schema(value_type = Vec<String>)]
    pub preferred_order: Vec<QualityTier>,
    /// Whether cider searches daily for a copy this profile ranks above a
    /// movie's or episode's best file, until a file meets `cutoff`, and
    /// replaces the held files with one; never on for a music profile.
    pub upgrade_allowed: bool,
    /// Stop upgrading once a release at this tier exists.
    #[schema(value_type = String)]
    pub cutoff: QualityTier,
    /// The release language the profile admits: `any`, or the lowercase ISO
    /// 639-1 code of one supported language (for example `en`), which admits a
    /// release stating that language or the title's original language. A music
    /// profile is always `any`.
    #[schema(value_type = String)]
    pub language: ProfileLanguage,
}

impl QualityProfileRequest {
    /// The domain [`QualityProfile`] this request names, its policy not yet
    /// validated.
    #[must_use]
    pub fn into_domain(self) -> QualityProfile {
        QualityProfile {
            name: self.name,
            media_type: self.media_type.into(),
            allowed: self.allowed,
            preferred_order: self.preferred_order,
            upgrade_allowed: self.upgrade_allowed,
            cutoff: self.cutoff,
            language: self.language,
        }
    }
}

pub(super) fn operator_routes() -> OperatorRoutes {
    OperatorRoutes::default()
        .route(
            ROUTE_QUALITY_PROFILES,
            get(list_quality_profiles).post(create_quality_profile),
        )
        .route(
            ROUTE_QUALITY_PROFILE_BY_ID,
            get(get_quality_profile)
                .put(update_quality_profile)
                .delete(delete_quality_profile),
        )
}

/// `GET /api/quality-profiles` — list every quality profile.
#[utoipa::path(
    get,
    path = "/api/quality-profiles",
    tag = "quality-profiles",
    responses((status = 200, description = "Quality profiles", body = [QualityProfileView])),
    security(("api_key" = []))
)]
pub async fn list_quality_profiles(
    State(storage): State<Storage>,
) -> Result<Json<Vec<QualityProfileView>>, CiderError> {
    let records = storage.quality_profiles().list().await?;
    let counts = storage.quality_profiles().title_counts().await?;
    Ok(Json(
        records
            .into_iter()
            .map(|record| view_counted(record, &counts))
            .collect(),
    ))
}

/// `GET /api/quality-profiles/{id}` — fetch one quality profile.
#[utoipa::path(
    get,
    path = "/api/quality-profiles/{id}",
    tag = "quality-profiles",
    params(("id" = i64, Path, description = "Quality profile id")),
    responses(
        (status = 200, description = "Quality profile", body = QualityProfileView),
        (status = 404, description = "No such profile")
    ),
    security(("api_key" = []))
)]
pub async fn get_quality_profile(
    State(storage): State<Storage>,
    Path(id): Path<i64>,
) -> Result<Json<QualityProfileView>, CiderError> {
    let record = storage
        .quality_profiles()
        .by_id(id)
        .await?
        .ok_or(CiderError::NotFound)?;
    Ok(Json(view_of(&storage, record).await?))
}

/// `POST /api/quality-profiles` — create a quality profile.
#[utoipa::path(
    post,
    path = "/api/quality-profiles",
    tag = "quality-profiles",
    request_body = QualityProfileRequest,
    responses((status = 201, description = "Created profile", body = QualityProfileView)),
    security(("api_key" = []))
)]
pub async fn create_quality_profile(
    State(storage): State<Storage>,
    body: AppJson<QualityProfileRequest>,
) -> Result<(StatusCode, Json<QualityProfileView>), CiderError> {
    let profile = body.into_inner().into_domain();
    validate_profile_policy(&profile)?;
    let created_at = time::now_whole_second();
    let record = storage
        .quality_profiles()
        .create(&NewQualityProfile {
            profile,
            created_at,
        })
        .await?;
    // A profile just created has no title using it yet.
    Ok((
        StatusCode::CREATED,
        Json(QualityProfileView::new(record, 0)),
    ))
}

/// `PUT /api/quality-profiles/{id}` — replace a quality profile's policy.
#[utoipa::path(
    put,
    path = "/api/quality-profiles/{id}",
    tag = "quality-profiles",
    params(("id" = i64, Path, description = "Quality profile id")),
    request_body = QualityProfileRequest,
    responses(
        (status = 200, description = "Updated profile", body = QualityProfileView),
        (status = 404, description = "No such profile")
    ),
    security(("api_key" = []))
)]
pub async fn update_quality_profile(
    State(storage): State<Storage>,
    Path(id): Path<i64>,
    body: AppJson<QualityProfileRequest>,
) -> Result<Json<QualityProfileView>, CiderError> {
    let profile = body.into_inner().into_domain();
    // media_type is immutable on update — a referenced profile whose media type
    // flips leaves every referencing movie/series/artist row incoherent. The
    // handler otherwise never pre-reads, so read the stored row to compare (and
    // to surface a clean 404 before the policy guards run).
    let stored = storage
        .quality_profiles()
        .by_id(id)
        .await?
        .ok_or(CiderError::NotFound)?;
    if stored.profile.media_type != profile.media_type {
        return Err(CiderError::BadRequest(format!(
            "media_type is immutable; profile {id} is `{}` and cannot change to `{}`",
            stored.profile.media_type.as_str(),
            profile.media_type.as_str()
        )));
    }
    validate_profile_policy(&profile)?;
    let record = storage
        .quality_profiles()
        .update(id, &QualityProfileUpdate { profile })
        .await?
        .ok_or(CiderError::NotFound)?;
    Ok(Json(view_of(&storage, record).await?))
}

// Only non-zero kinds appear; `series` is invariant under pluralisation.
fn describe_references(counts: &ProfileReferenceCounts) -> String {
    let mut parts: Vec<String> = Vec::new();
    if counts.movies > 0 {
        let plural = if counts.movies == 1 { "" } else { "s" };
        parts.push(format!("{} movie{plural}", counts.movies));
    }
    if counts.series > 0 {
        parts.push(format!("{} series", counts.series));
    }
    if counts.artists > 0 {
        let plural = if counts.artists == 1 { "" } else { "s" };
        parts.push(format!("{} artist{plural}", counts.artists));
    }
    parts.join(", ")
}

/// `DELETE /api/quality-profiles/{id}` — delete a quality profile.
///
/// One of the three seeded profiles cannot be deleted (it may be edited); that
/// `409 Conflict` takes precedence. A profile still referenced by a movie,
/// series, or artist is also a `409` — the handler counts the references and
/// names them in the message rather than letting the opaque `quality_profile_id`
/// FK-RESTRICT error surface as a `500`.
#[utoipa::path(
    delete,
    path = "/api/quality-profiles/{id}",
    tag = "quality-profiles",
    params(("id" = i64, Path, description = "Quality profile id")),
    responses(
        (status = 204, description = "Deleted"),
        (status = 404, description = "No such profile"),
        (status = 409, description = "Seeded profile, or in use by a movie, series, or artist")
    ),
    security(("api_key" = []))
)]
pub async fn delete_quality_profile(
    State(storage): State<Storage>,
    Path(id): Path<i64>,
) -> Result<StatusCode, CiderError> {
    if is_seeded_profile(id) {
        return Err(CiderError::Conflict(format!(
            "quality profile {id} is a seeded profile and cannot be deleted (it may be edited)"
        )));
    }
    storage
        .quality_profiles()
        .by_id(id)
        .await?
        .ok_or(CiderError::NotFound)?;
    let references = storage.quality_profiles().count_references(id).await?;
    if references.any() {
        return Err(CiderError::Conflict(format!(
            "quality profile {id} is in use by {}",
            describe_references(&references)
        )));
    }
    storage.quality_profiles().delete(id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod test {
    use cider_storage::ProfileReferenceCounts;

    use super::describe_references;

    #[test]
    fn describe_references_pluralises_and_joins_every_kind() {
        let counts = ProfileReferenceCounts {
            movies: 3,
            series: 1,
            artists: 2,
        };
        assert_eq!(
            "3 movies, 1 series, 2 artists",
            describe_references(&counts)
        );
    }

    #[test]
    fn describe_references_keeps_singulars_and_skips_zero_kinds() {
        let counts = ProfileReferenceCounts {
            movies: 1,
            series: 0,
            artists: 1,
        };
        assert_eq!("1 movie, 1 artist", describe_references(&counts));
    }
}
