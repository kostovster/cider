//! Write-path request DTOs for the movie routes.
//!
//! These deserialise operator input and map it onto the cider-import
//! orchestrator types ([`AddMovie`], [`SearchResult`]). Validation that the
//! domain newtypes enforce (`TmdbId` positivity) is run here so a bad value is
//! a clean `400`, never a panic.

use cider_common::error::CiderError;
use cider_core::TmdbId;
use cider_import::{AddMovie, MoviePatch, SearchResult};
use serde::Deserialize;
use utoipa::{IntoParams, ToSchema};

/// Query parameters for `GET /api/movies` — the list filter.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct MovieListParams {
    /// Restrict to monitored / unmonitored movies.
    #[serde(default)]
    pub monitored: Option<bool>,
    /// Restrict to a single root folder.
    #[serde(default)]
    pub root_folder_id: Option<i64>,
    /// Restrict to a single quality profile.
    #[serde(default)]
    pub quality_profile_id: Option<i64>,
    /// Lower bound on release year (inclusive).
    #[serde(default)]
    pub year_min: Option<i64>,
    /// Upper bound on release year (inclusive).
    #[serde(default)]
    pub year_max: Option<i64>,
    /// Substring the title must contain (matched literally, ignoring ASCII
    /// case).
    #[serde(default)]
    pub title: Option<String>,
}

/// Query parameters for `GET /api/movies/lookup` — the metadata search.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct LookupParams {
    /// The search text forwarded to the metadata provider.
    pub query: String,
    /// Optional release-year constraint.
    #[serde(default)]
    pub year: Option<u16>,
}

/// Body for `POST /api/movies` — add a movie from a TMDB id.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AddMovieRequest {
    /// TMDB id to fetch and persist.
    pub tmdb_id: i64,
    /// Root folder the movie's files live under.
    pub root_folder_id: i64,
    /// Quality profile the grab/upgrade decision uses.
    pub quality_profile_id: i64,
    /// Whether the movie starts in the search loop.
    pub monitored: bool,
}

impl AddMovieRequest {
    /// Validate the request into an [`AddMovie`].
    ///
    /// # Errors
    /// [`CiderError::BadRequest`] for a non-positive TMDB id.
    pub fn into_domain(self) -> Result<AddMovie, CiderError> {
        TmdbId::try_from(self.tmdb_id)
            .map_err(|err| CiderError::BadRequest(err.to_string()))
            .map(|tmdb_id| AddMovie {
                tmdb_id,
                root_folder_id: self.root_folder_id,
                quality_profile_id: self.quality_profile_id,
                monitored: self.monitored,
            })
    }
}

/// Body for `PATCH /api/movies/{id}` — partial update of editable placement.
///
/// An absent field leaves the column unchanged; a present field replaces it.
/// Identity (`tmdb_id`), metadata, and file-derived state are not editable
/// here.
#[derive(Debug, Default, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateMovieRequest {
    /// New monitored flag, or absent to leave unchanged.
    #[serde(default)]
    pub monitored: Option<bool>,
    /// New root folder the movie's files live under, or absent to leave
    /// unchanged. Must reference an existing movies-type root folder.
    #[serde(default)]
    pub root_folder_id: Option<i64>,
    /// New quality profile the grab/upgrade decision uses, or absent to leave
    /// unchanged. Must reference an existing movies-type profile.
    #[serde(default)]
    pub quality_profile_id: Option<i64>,
}

impl From<UpdateMovieRequest> for MoviePatch {
    fn from(request: UpdateMovieRequest) -> Self {
        Self {
            monitored: request.monitored,
            root_folder_id: request.root_folder_id,
            quality_profile_id: request.quality_profile_id,
        }
    }
}

/// Body for `POST /api/movies/{id}/grab` — grab a chosen release.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct GrabReleaseRequest {
    /// Stable content-derived release id (echoed from a search result).
    pub release_id: String,
    /// Raw release title.
    pub title: String,
    /// Magnet, `.torrent` or `.nzb` URL — the download target.
    pub download_url: String,
    /// Source indexer label, recorded on the history row.
    #[serde(default)]
    pub indexer: Option<String>,
    /// Total release size in bytes.
    #[serde(default)]
    pub size_bytes: u64,
    /// Seeder count, when known.
    #[serde(default)]
    pub seeders: Option<u32>,
    /// Total score against the active profile.
    #[serde(default)]
    pub score_total: i32,
}

impl From<GrabReleaseRequest> for SearchResult {
    fn from(request: GrabReleaseRequest) -> Self {
        Self {
            release_id: request.release_id,
            title: request.title,
            download_url: request.download_url,
            size_bytes: request.size_bytes,
            seeders: request.seeders,
            score_total: request.score_total,
            quality: String::new(),
            published_at: 0,
            tracker: request.indexer,
        }
    }
}

impl From<MovieListParams> for cider_storage::MovieFilter {
    fn from(params: MovieListParams) -> Self {
        Self {
            ids: None,
            monitored: params.monitored,
            root_folder_id: params.root_folder_id,
            quality_profile_id: params.quality_profile_id,
            year_min: params.year_min,
            year_max: params.year_max,
            title_contains: params.title,
            released_within: None,
        }
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::panic)]
    use super::{AddMovieRequest, UpdateMovieRequest};

    fn request(tmdb_id: i64) -> AddMovieRequest {
        AddMovieRequest {
            tmdb_id,
            root_folder_id: 1,
            quality_profile_id: 2,
            monitored: true,
        }
    }

    #[test]
    fn valid_request_maps_to_add_movie() {
        let add = request(550).into_domain().expect("valid");
        assert_eq!(550, add.tmdb_id.get());
    }

    #[test]
    fn non_positive_tmdb_id_is_bad_request() {
        let err = request(0).into_domain().expect_err("rejects");
        assert!(matches!(
            err,
            cider_common::error::CiderError::BadRequest(_)
        ));
    }

    #[test]
    fn the_add_and_patch_bodies_refuse_an_availability_field() {
        let add = serde_json::from_value::<AddMovieRequest>(serde_json::json!({
            "tmdb_id": 550,
            "root_folder_id": 1,
            "quality_profile_id": 2,
            "monitored": true,
            "availability_min": "released",
        }));
        let patch = serde_json::from_value::<UpdateMovieRequest>(serde_json::json!({
            "availability_min": "released",
        }));
        assert_eq!(
            (true, true),
            (add.is_err(), patch.is_err()),
            "neither body takes availability_min any more",
        );
    }
}
