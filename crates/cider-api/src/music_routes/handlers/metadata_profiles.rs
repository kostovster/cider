//! `/api/metadata-profiles`: which release types of an artist start monitored.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use cider_common::api::AppJson;
use cider_common::error::CiderError;
use cider_core::MetadataProfile;
use cider_storage::{NewMetadataProfile, Storage};

use crate::config_routes::time;
use crate::music_routes::request::MetadataProfileRequest;
use crate::music_routes::view::MetadataProfileView;

/// The ids of the three first seeded metadata profiles (Standard / None /
/// Compilations). They may be edited but not deleted.
pub const SEEDED_PROFILE_IDS: [i64; 3] = [1, 2, 3];

/// Whether `profile` is seeded: one of the first three seeds, or the default.
/// A seeded profile may be edited but not deleted, and its kind is fixed.
#[must_use]
pub fn is_seeded_profile(profile: &MetadataProfile) -> bool {
    SEEDED_PROFILE_IDS.contains(&profile.id) || profile.is_default
}

/// `GET /api/metadata-profiles` — list every metadata profile.
#[utoipa::path(
    get,
    path = "/api/metadata-profiles",
    tag = "metadata-profiles",
    responses((status = 200, description = "Metadata profiles", body = [MetadataProfileView])),
    security(("api_key" = []))
)]
pub async fn list_metadata_profiles(
    State(storage): State<Storage>,
) -> Result<Json<Vec<MetadataProfileView>>, CiderError> {
    let profiles = storage.metadata_profiles().list().await?;
    Ok(Json(
        profiles
            .into_iter()
            .map(MetadataProfileView::from)
            .collect(),
    ))
}

/// `POST /api/metadata-profiles` — create a metadata profile.
#[utoipa::path(
    post,
    path = "/api/metadata-profiles",
    tag = "metadata-profiles",
    request_body = MetadataProfileRequest,
    responses(
        (status = 201, description = "Created profile", body = MetadataProfileView),
        (status = 400, description = "Unknown kind"),
        (status = 422, description = "Unknown release type")
    ),
    security(("api_key" = []))
)]
pub async fn create_metadata_profile(
    State(storage): State<Storage>,
    body: AppJson<MetadataProfileRequest>,
) -> Result<(StatusCode, Json<MetadataProfileView>), CiderError> {
    let (name, kind, allowed_release_types) = body.into_inner().into_parts()?;
    let created_at = time::now_whole_second();
    let profile = storage
        .metadata_profiles()
        .create(&NewMetadataProfile {
            name,
            kind,
            allowed_release_types,
            created_at,
        })
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(MetadataProfileView::from(profile)),
    ))
}

/// `PATCH /api/metadata-profiles/{id}` — replace a metadata profile's policy.
///
/// A seeded profile, the default among them, may be edited, but its kind is
/// fixed (`409`).
#[utoipa::path(
    patch,
    path = "/api/metadata-profiles/{id}",
    tag = "metadata-profiles",
    params(("id" = i64, Path, description = "Metadata profile id")),
    request_body = MetadataProfileRequest,
    responses(
        (status = 200, description = "Updated profile", body = MetadataProfileView),
        (status = 400, description = "Unknown kind"),
        (status = 404, description = "No such profile"),
        (status = 422, description = "Unknown release type")
    ),
    security(("api_key" = []))
)]
pub async fn update_metadata_profile(
    State(storage): State<Storage>,
    Path(id): Path<i64>,
    body: AppJson<MetadataProfileRequest>,
) -> Result<Json<MetadataProfileView>, CiderError> {
    let existing = storage
        .metadata_profiles()
        .by_id(id)
        .await?
        .ok_or(CiderError::NotFound)?;
    // `created_at` is immutable; the validated request supplies the rest.
    let profile: MetadataProfile = body.into_inner().into_profile(&existing)?;
    // A seeded profile may be edited (name + allowed set), but its `kind` names
    // the template it is seeded from, so a kind change on one is rejected.
    if is_seeded_profile(&existing) && profile.kind != existing.kind {
        return Err(CiderError::Conflict(format!(
            "metadata profile {id} is a seeded profile; its kind ({}) cannot be changed",
            existing.kind.as_str()
        )));
    }
    storage
        .metadata_profiles()
        .update(id, &profile)
        .await?
        .map(|updated| Json(MetadataProfileView::from(updated)))
        .ok_or(CiderError::NotFound)
}

/// `DELETE /api/metadata-profiles/{id}` — delete a custom metadata profile.
///
/// A seeded profile, the default among them, cannot be deleted (`409`). A
/// custom profile still referenced by an artist cannot be deleted either: the
/// handler pre-checks the reference and returns a `409` rather than letting the
/// FK RESTRICT bubble a `500`.
#[utoipa::path(
    delete,
    path = "/api/metadata-profiles/{id}",
    tag = "metadata-profiles",
    params(("id" = i64, Path, description = "Metadata profile id")),
    responses(
        (status = 204, description = "Deleted"),
        (status = 404, description = "No such profile"),
        (status = 409, description = "Seeded profile, or in use by an artist")
    ),
    security(("api_key" = []))
)]
pub async fn delete_metadata_profile(
    State(storage): State<Storage>,
    Path(id): Path<i64>,
) -> Result<StatusCode, CiderError> {
    let profile = storage
        .metadata_profiles()
        .by_id(id)
        .await?
        .ok_or(CiderError::NotFound)?;
    if is_seeded_profile(&profile) {
        return Err(CiderError::Conflict(format!(
            "metadata profile {id} is a seeded profile and cannot be deleted (it may be edited)"
        )));
    }
    // Pre-check the FK reference: an artist still pointing at this profile would
    // hit the RESTRICT and surface as a bubbled 500. Detect it here and return a
    // clean 409 instead (the storage layer does not classify FK violations).
    let referenced = storage
        .artists()
        .list()
        .await?
        .iter()
        .any(|artist| artist.metadata_profile_id == id);
    if referenced {
        return Err(CiderError::Conflict(format!(
            "metadata profile {id} is in use by one or more artists and cannot be deleted"
        )));
    }
    storage.metadata_profiles().delete(id).await?;
    Ok(StatusCode::NO_CONTENT)
}
