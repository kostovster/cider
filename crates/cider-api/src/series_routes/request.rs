//! Write-path request DTOs for the series routes.
//!
//! Every query-param struct carries `#[derive(IntoParams)]
//! #[into_params(parameter_in = Query)]`. Without the explicit
//! `parameter_in = Query`, utoipa (built here without `axum_extras`) defaults
//! every field to a *path* parameter, which silently ships a wrong spec.

use cider_common::error::CiderError;
use cider_core::{SeriesAlias, SeriesStatus, TmdbId};
use serde::Deserialize;
use utoipa::{IntoParams, ToSchema};

use crate::series_routes::port::{AddSeries, SeasonMonitor, SeriesPatch, SeriesSource};

/// Query parameters for `GET /api/series` — the list filter.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct SeriesListParams {
    /// Restrict to monitored / unmonitored series.
    #[serde(default)]
    pub monitored: Option<bool>,
    /// Restrict to a single root folder.
    #[serde(default)]
    pub root_folder_id: Option<i64>,
    /// Restrict to a single quality profile.
    #[serde(default)]
    pub quality_profile_id: Option<i64>,
    /// Restrict to a single broadcast status.
    #[serde(default)]
    #[param(inline)]
    pub status: Option<SeriesStatusInput>,
    /// Free-text title substring the series must contain (matched literally,
    /// ignoring ASCII case).
    #[serde(default)]
    pub q: Option<String>,
}

impl From<SeriesListParams> for cider_storage::SeriesFilter {
    fn from(params: SeriesListParams) -> Self {
        Self {
            ids: None,
            monitored: params.monitored,
            root_folder_id: params.root_folder_id,
            quality_profile_id: params.quality_profile_id,
            status: params.status.map(Into::into),
            title_contains: params.q,
        }
    }
}

/// The broadcast status a series list is restricted to.
#[derive(Debug, Clone, Copy, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SeriesStatusInput {
    Continuing,
    Ended,
    Upcoming,
}

impl From<SeriesStatusInput> for SeriesStatus {
    fn from(input: SeriesStatusInput) -> Self {
        match input {
            SeriesStatusInput::Continuing => Self::Continuing,
            SeriesStatusInput::Ended => Self::Ended,
            SeriesStatusInput::Upcoming => Self::Upcoming,
        }
    }
}

/// Query parameters for `GET /api/series/lookup` — the metadata search.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct SeriesLookupParams {
    /// The search text forwarded to the series-metadata providers.
    pub query: String,
    /// Optional first-air-year constraint.
    #[serde(default)]
    pub year: Option<u16>,
}

/// Query parameters for `GET /api/calendar` — the air-date window.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct CalendarParams {
    /// Inclusive window start, RFC3339.
    pub start: String,
    /// Exclusive window end, RFC3339.
    pub end: String,
    /// When `true` (the default), restrict to monitored episodes, movies and
    /// albums, and the ones holding a file.
    #[serde(default = "default_monitored")]
    pub monitored: bool,
}

const fn default_monitored() -> bool {
    true
}

const TMDB_ID_REQUIRED: &str = "tmdb_id is required: a series is added by its TMDB id";

/// Body for `POST /api/series` — add a series by its TMDB id.
#[derive(Debug, Deserialize, ToSchema)]
pub struct AddSeriesRequest {
    /// TMDB id to resolve to a TVDB id, then fetch and persist. Required.
    #[serde(default)]
    #[schema(required = true, nullable = false)]
    pub tmdb_id: Option<i64>,
    /// Root folder the series' files live under.
    pub root_folder_id: i64,
    /// Quality profile the grab/upgrade decision uses.
    pub quality_profile_id: i64,
    /// Whether the series starts monitored: `false` monitors no season, now or
    /// later (the series reads unmonitored); `true` applies `season_monitor`.
    pub monitored: bool,
    /// Which season(s) start monitored (`LatestOnly`, `All`, `None`). Defaults
    /// to `LatestOnly`. Ignored when `monitored` is `false` (which forces `None`).
    #[serde(default)]
    pub season_monitor: SeasonMonitorInput,
}

/// Wire enum for the add request's `season_monitor` choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, ToSchema)]
pub enum SeasonMonitorInput {
    /// Monitor the latest season and every season that has not started, those the
    /// series gains later included (the default).
    #[default]
    LatestOnly,
    /// Monitor every season, those the series gains later included.
    All,
    /// Monitor no season, now or later.
    None,
}

impl From<SeasonMonitorInput> for SeasonMonitor {
    fn from(input: SeasonMonitorInput) -> Self {
        match input {
            SeasonMonitorInput::LatestOnly => Self::LatestOnly,
            SeasonMonitorInput::All => Self::All,
            SeasonMonitorInput::None => Self::None,
        }
    }
}

impl AddSeriesRequest {
    /// Validate the request into an [`AddSeries`].
    ///
    /// # Errors
    /// [`CiderError::BadRequest`] when `tmdb_id` is absent or non-positive.
    pub fn into_domain(self) -> Result<AddSeries, CiderError> {
        let tmdb_id = self
            .tmdb_id
            .ok_or_else(|| CiderError::BadRequest(TMDB_ID_REQUIRED.to_owned()))
            .and_then(|tmdb| {
                TmdbId::try_from(tmdb).map_err(|err| CiderError::BadRequest(err.to_string()))
            })?;
        Ok(AddSeries {
            source: SeriesSource::Tmdb(tmdb_id),
            root_folder_id: self.root_folder_id,
            quality_profile_id: self.quality_profile_id,
            monitored: self.monitored,
            season_monitor: self.season_monitor.into(),
        })
    }
}

/// Body for `PATCH /api/series/{id}` — partial update of monitoring and
/// editable placement.
///
/// An absent field leaves the column unchanged; a present field replaces it.
/// Identity (`tvdb_id`), metadata, and file-derived state are not editable here.
#[derive(Debug, Default, Deserialize, ToSchema)]
pub struct UpdateSeriesRequest {
    /// Set the series monitored (`true`) or unmonitored (`false`), or absent to
    /// leave unchanged. It sets every season and episode of the series, and
    /// whether the seasons it gains later are monitored, to the given value.
    #[serde(default)]
    pub monitored: Option<bool>,
    /// Whether the seasons that have not started download when they air, those
    /// the series gains later included; absent to leave unchanged. A season that
    /// has started is never changed. Turning it on first reads the series'
    /// metadata again, and changes nothing when that fails.
    #[serde(default)]
    pub new_seasons: Option<bool>,
    /// New quality profile, or absent to leave unchanged. Must reference an
    /// existing TV-type profile.
    #[serde(default)]
    pub quality_profile_id: Option<i64>,
    /// New root folder, or absent to leave unchanged. Must reference an existing
    /// TV-type root folder.
    #[serde(default)]
    pub root_folder_id: Option<i64>,
}

impl From<UpdateSeriesRequest> for SeriesPatch {
    fn from(request: UpdateSeriesRequest) -> Self {
        Self {
            monitored: request.monitored,
            new_seasons: request.new_seasons,
            quality_profile_id: request.quality_profile_id,
            root_folder_id: request.root_folder_id,
        }
    }
}

const MAX_SERIES_ALIASES: usize = 16;

/// Body for `PUT /api/series/{id}/aliases` — the series' whole list of extra
/// release names, at most 16; `[]` clears it.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SetSeriesAliasesRequest {
    /// The release names, in the order the series keeps them.
    pub aliases: Vec<SeriesAliasInput>,
}

/// One extra release name of a series.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SeriesAliasInput {
    /// The whole title a release writes before its season marker, at most 512
    /// bytes, ending in no parenthesised year or country.
    pub title: String,
    /// The four-digit year a release may write beside the title; absent admits
    /// any year.
    #[serde(default)]
    pub year: Option<u16>,
}

impl SetSeriesAliasesRequest {
    /// Validate the request into the aliases it names.
    ///
    /// # Errors
    /// [`CiderError::BadRequest`] naming the refused title, or the limit when
    /// the list holds more than 16.
    pub fn into_domain(self) -> Result<Vec<SeriesAlias>, CiderError> {
        if MAX_SERIES_ALIASES < self.aliases.len() {
            Err(CiderError::BadRequest(format!(
                "a series takes at most {MAX_SERIES_ALIASES} release names, not {}",
                self.aliases.len()
            )))
        } else {
            self.aliases
                .into_iter()
                .map(|alias| {
                    SeriesAlias::new(&alias.title, alias.year)
                        .map_err(|err| CiderError::BadRequest(format!("{:?}: {err}", alias.title)))
                })
                .collect()
        }
    }
}

/// Body for the season / episode monitor-toggle PATCH routes.
#[derive(Debug, Deserialize, ToSchema)]
pub struct SetMonitoredRequest {
    /// The new monitored flag.
    pub monitored: bool,
}

/// Body for the series / season / episode grab routes — the chosen release.
///
/// The grab always targets the series (the import loop claims TV downloads by
/// series), so the three routes share this body; the scope segment only selects
/// which search the operator grabbed the release from.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct GrabSeriesRequest {
    /// Stable content-derived release id (echoed from a search result).
    pub release_id: String,
    /// Raw release title.
    pub title: String,
    /// Magnet, `.torrent` or `.nzb` URL — the download target.
    pub download_url: String,
    /// Source indexer label, recorded on the history row.
    #[serde(default)]
    pub indexer: Option<String>,
}

impl GrabSeriesRequest {
    #[must_use]
    pub fn into_release(self) -> cider_search::GrabRelease {
        cider_search::GrabRelease {
            release_id: self.release_id,
            title: self.title,
            download_url: self.download_url,
            indexer: self.indexer,
        }
    }
}

#[cfg(test)]
mod test {
    use super::{AddSeriesRequest, SeasonMonitorInput, TMDB_ID_REQUIRED};
    use crate::series_routes::port::{SeasonMonitor, SeriesSource};

    fn request(tmdb_id: Option<i64>) -> AddSeriesRequest {
        AddSeriesRequest {
            tmdb_id,
            root_folder_id: 1,
            quality_profile_id: 2,
            monitored: true,
            season_monitor: SeasonMonitorInput::default(),
        }
    }

    #[test]
    fn tmdb_only_request_maps_to_add_series() {
        let add = request(Some(1396)).into_domain().expect("valid");
        assert_eq!(
            (
                SeriesSource::Tmdb(1396_u32.try_into().expect("tmdb")),
                SeasonMonitor::LatestOnly,
            ),
            (add.source, add.season_monitor),
        );
    }

    #[test]
    fn a_request_without_tmdb_id_is_bad_request_naming_it() {
        let err = request(None).into_domain().expect_err("rejects");
        assert!(
            matches!(&err, cider_common::error::CiderError::BadRequest(message) if message == TMDB_ID_REQUIRED),
            "got {err:?}",
        );
    }

    #[test]
    fn non_positive_id_is_bad_request() {
        let err = request(Some(0)).into_domain().expect_err("rejects");
        assert!(matches!(
            err,
            cider_common::error::CiderError::BadRequest(_)
        ));
    }

    #[test]
    fn season_monitor_default_is_latest_only() {
        assert_eq!(
            SeasonMonitorInput::LatestOnly,
            SeasonMonitorInput::default()
        );
    }
}
