//! Write-path request DTOs for the music routes.
//!
//! Validation the domain newtypes enforce (`MbId` shape, the `ReleaseType` /
//! `MetadataProfileKind` contract strings) is run here so a bad value is a clean
//! `400` / `422`, never a panic.
//!
//! Every query-param struct carries `#[derive(IntoParams)]
//! #[into_params(parameter_in = Query)]` — without the explicit `parameter_in =
//! Query`, utoipa (built here without `axum_extras`) defaults every field to a
//! *path* parameter, which silently ships a wrong spec.

use cider_common::error::CiderError;
use cider_core::{MbId, MetadataProfile, MetadataProfileKind, ReleaseType};
use cider_search::{GrabRelease, ReleaseOrigin};
use serde::Deserialize;
use utoipa::{IntoParams, ToSchema};

use crate::music_routes::port::{AddArtist, ArtistListFilter, ArtistPatch};

/// Query parameters for `GET /api/artists` — the list filter.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ArtistListParams {
    /// Restrict to monitored / unmonitored artists.
    #[serde(default)]
    pub monitored: Option<bool>,
    /// Restrict to a single metadata profile.
    #[serde(default)]
    pub metadata_profile: Option<i64>,
    /// Restrict to a single root folder.
    #[serde(default)]
    pub root_folder: Option<i64>,
    /// Free-text artist-name substring the artist must contain (matched
    /// literally, case-insensitive).
    #[serde(default)]
    pub q: Option<String>,
}

impl From<ArtistListParams> for ArtistListFilter {
    fn from(params: ArtistListParams) -> Self {
        Self {
            monitored: params.monitored,
            metadata_profile_id: params.metadata_profile,
            root_folder_id: params.root_folder,
            name_contains: params.q,
        }
    }
}

/// Query parameters for `GET /api/albums`: an album-title filter and a cap.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct AlbumListParams {
    /// Free-text album-title substring the album must contain (matched
    /// literally, case-insensitive).
    #[serde(default)]
    pub q: Option<String>,
    /// Return at most this many albums (the first in title order), so a
    /// capped consumer such as the command palette does not make the server
    /// build every match's facets. Absent returns every match.
    #[serde(default)]
    pub limit: Option<usize>,
}

/// Query parameters for `GET /api/artists/lookup` — the MusicBrainz search.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ArtistLookupParams {
    /// The search text forwarded to the music-metadata provider; with no words
    /// in it the answer is empty.
    pub query: String,
}

/// Query parameters for `GET /api/albums/lookup` — the MusicBrainz
/// release-group search.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct AlbumLookupParams {
    /// The search text forwarded to the music-metadata provider; with no words
    /// in it the answer is empty.
    pub query: String,
}

/// Body for `POST /api/artists` — add an artist from a MusicBrainz id.
#[derive(Debug, Deserialize, ToSchema)]
pub struct AddArtistRequest {
    /// MusicBrainz id (artist MBID) to fetch and persist.
    pub mb_id: String,
    /// Root folder the artist's files live under.
    pub root_folder_id: i64,
    /// Quality profile the grab/upgrade decision uses.
    pub quality_profile_id: i64,
    /// Metadata profile whose allowed release types drive which albums start
    /// monitored while no release group is picked.
    pub metadata_profile_id: i64,
    /// Whether the artist starts monitored. Defaults to `true`. Top-level
    /// monitored is DERIVED from the albums (an artist is monitored iff any album
    /// is), so `false` here means monitor no album (children-all-unmonitored);
    /// `true` monitors the picked release group alone or, with none picked, lets
    /// the metadata profile's `allowed_release_types` decide per album.
    #[serde(default = "default_monitored")]
    pub monitored: bool,
    /// MusicBrainz release group (release-group MBID) the operator picked
    /// among the artist's releases: the only one monitored, whatever the
    /// metadata profile allows, unless `monitored` is `false`. MusicBrainz must
    /// credit the artist with it (else `422`), and another artist's album must
    /// not hold it (else `409`); either way nothing is added.
    #[serde(default)]
    pub release_group_mb_id: Option<String>,
}

const fn default_monitored() -> bool {
    true
}

impl AddArtistRequest {
    /// Validate the request into an [`AddArtist`].
    ///
    /// # Errors
    /// [`CiderError::BadRequest`] for a malformed MusicBrainz id.
    pub fn into_domain(self) -> Result<AddArtist, CiderError> {
        let mb_id = parse_mb_id(self.mb_id)?;
        let release_group = self.release_group_mb_id.map(parse_mb_id).transpose()?;
        Ok(AddArtist {
            mb_id,
            root_folder_id: self.root_folder_id,
            quality_profile_id: self.quality_profile_id,
            metadata_profile_id: self.metadata_profile_id,
            monitored: self.monitored,
            release_group,
        })
    }
}

/// Body for `POST /api/artists/{id}/albums` — add one release group to an
/// artist the library holds.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AddArtistAlbumRequest {
    /// MusicBrainz release group (release-group MBID) to add. Unless the
    /// artist's album already holds it, MusicBrainz must credit the artist with
    /// it (else `422`), and another artist's album must not hold it (else `409`).
    pub release_group_mb_id: String,
}

impl AddArtistAlbumRequest {
    /// The release group the request names.
    ///
    /// # Errors
    /// [`CiderError::BadRequest`] for a malformed MusicBrainz id.
    pub fn into_domain(self) -> Result<MbId, CiderError> {
        parse_mb_id(self.release_group_mb_id)
    }
}

/// Body for `POST /api/artists/{id}/studio-albums` — get the studio albums the
/// artist lacks.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct GetStudioAlbumsRequest {
    /// How many albums the caller expects to get, as the artist's
    /// `studio_albums_lacking` names them. With any other number to get, nothing
    /// is monitored (`409`).
    pub albums: u64,
}

fn parse_mb_id(raw: String) -> Result<MbId, CiderError> {
    MbId::try_from(raw).map_err(|err| CiderError::BadRequest(err.to_string()))
}

/// Body for `PATCH /api/artists/{id}` — partial update of editable placement.
///
/// An absent field leaves the column unchanged; a present field replaces it.
/// Identity (`mb_id`), metadata, and file-derived state are not editable here.
#[derive(Debug, Default, Deserialize, ToSchema)]
pub struct UpdateArtistRequest {
    /// Set the artist monitored (`true`) or unmonitored (`false`), or absent to
    /// leave unchanged. Top-level monitored is DERIVED from the albums, so this
    /// is a fan-out: `true` monitors the albums whose type the artist's
    /// metadata profile allows (after a `metadata_profile_id` in the same
    /// request), skipping an album the artist's MusicBrainz discography leaves
    /// out, and `409` when that leaves none; `false` unmonitors every album.
    #[serde(default)]
    pub monitored: Option<bool>,
    /// New metadata profile, or absent to leave unchanged.
    #[serde(default)]
    pub metadata_profile_id: Option<i64>,
    /// New quality profile, or absent to leave unchanged. Must reference an
    /// existing music-type profile.
    #[serde(default)]
    pub quality_profile_id: Option<i64>,
    /// New root folder, or absent to leave unchanged. Must reference an existing
    /// music-type root folder.
    #[serde(default)]
    pub root_folder_id: Option<i64>,
}

impl From<UpdateArtistRequest> for ArtistPatch {
    fn from(request: UpdateArtistRequest) -> Self {
        Self {
            monitored: request.monitored,
            metadata_profile_id: request.metadata_profile_id,
            quality_profile_id: request.quality_profile_id,
            root_folder_id: request.root_folder_id,
        }
    }
}

/// Body for the album monitor-toggle PATCH route.
#[derive(Debug, Deserialize, ToSchema)]
pub struct SetAlbumMonitoredRequest {
    /// The new monitored flag.
    pub monitored: bool,
}

/// Body for the track monitor-toggle PATCH route: whether a track that is not
/// on its album's standard edition is wanted again (`true`) or optional.
#[derive(Debug, Deserialize, ToSchema)]
pub struct SetTrackMonitoredRequest {
    /// Whether the track is wanted.
    pub monitored: bool,
}

/// Body for `POST /api/artists/{id}/albums/{album_id}/grab` — grab a release the
/// operator chose from the album-search results.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct GrabAlbumRequest {
    /// Stable content-derived release id (echoed from a search result).
    pub release_id: String,
    /// Raw release title.
    pub title: String,
    /// Magnet, `.torrent`, `.nzb` or `slsk://` URL — the download target.
    pub download_url: String,
    /// Source indexer label, recorded on the history row.
    #[serde(default)]
    pub indexer: Option<String>,
    /// The search result's `pack` badge: the artist pack fallback chose the
    /// release, so only the album's files download.
    #[serde(default)]
    pub pack: bool,
}

impl GrabAlbumRequest {
    /// The search that chose the release.
    #[must_use]
    pub const fn origin(&self) -> ReleaseOrigin {
        if self.pack {
            ReleaseOrigin::PackFallback
        } else {
            ReleaseOrigin::AlbumSearch
        }
    }

    #[must_use]
    pub fn into_release(self) -> GrabRelease {
        GrabRelease {
            release_id: self.release_id,
            title: self.title,
            download_url: self.download_url,
            indexer: self.indexer,
        }
    }
}

/// Create / replace body for a metadata profile. PATCH-shaped on
/// `/api/metadata-profiles/{id}` (the whole policy is supplied: name + kind +
/// the allowed-release-type set).
#[derive(Debug, Deserialize, ToSchema)]
pub struct MetadataProfileRequest {
    /// Operator-chosen display name.
    pub name: String,
    /// Profile kind (`Standard`, `None`, `Compilations`).
    pub kind: String,
    /// The release types this profile monitors (`Album`, `Ep`, `Single`,
    /// `Compilation`, `Live`, `Soundtrack`, `Other`).
    pub allowed_release_types: Vec<String>,
}

impl MetadataProfileRequest {
    /// Validate the request into the cider-core `(name, kind,
    /// allowed_release_types)` parts.
    ///
    /// # Errors
    /// [`CiderError::BadRequest`] for an unrecognised `kind` string;
    /// [`CiderError::Unprocessable`] (422) for an `allowed_release_types` entry
    /// that is not a `ReleaseType` variant.
    pub fn into_parts(self) -> Result<(String, MetadataProfileKind, Vec<ReleaseType>), CiderError> {
        let kind = MetadataProfileKind::parse(&self.kind).ok_or_else(|| {
            CiderError::BadRequest(format!("unknown metadata-profile kind {:?}", self.kind))
        })?;
        let allowed = self
            .allowed_release_types
            .iter()
            .map(|raw| {
                ReleaseType::parse(raw).ok_or_else(|| {
                    CiderError::Unprocessable(format!("unknown release type {raw:?}"))
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok((self.name, kind, allowed))
    }

    /// Validate into a full [`MetadataProfile`] replacing `existing`'s policy,
    /// keeping its id, creation time and default mark, which no request edits.
    ///
    /// # Errors
    /// As [`Self::into_parts`].
    pub fn into_profile(self, existing: &MetadataProfile) -> Result<MetadataProfile, CiderError> {
        let (name, kind, allowed_release_types) = self.into_parts()?;
        Ok(MetadataProfile {
            id: existing.id,
            name,
            kind,
            allowed_release_types,
            is_default: existing.is_default,
            created_at: existing.created_at,
        })
    }
}

#[cfg(test)]
mod test {
    use super::{AddArtistRequest, MetadataProfileRequest};
    use cider_core::{MetadataProfileKind, ReleaseType};

    fn add_request(mb_id: &str) -> AddArtistRequest {
        AddArtistRequest {
            mb_id: mb_id.to_owned(),
            root_folder_id: 1,
            quality_profile_id: 2,
            metadata_profile_id: 3,
            monitored: true,
            release_group_mb_id: None,
        }
    }

    #[test]
    fn a_picked_release_group_maps_to_add_artist_and_a_malformed_one_is_bad_request() {
        const RELEASE_GROUP: &str = "b1392450-e666-3926-a536-22c65f834433";
        let picked = AddArtistRequest {
            release_group_mb_id: Some(RELEASE_GROUP.to_owned()),
            ..add_request("83d91898-7763-47d7-b03b-b92132375c47")
        }
        .into_domain()
        .expect("valid");
        let malformed = AddArtistRequest {
            release_group_mb_id: Some("not-a-uuid".to_owned()),
            ..add_request("83d91898-7763-47d7-b03b-b92132375c47")
        }
        .into_domain();

        assert_eq!(
            Some(RELEASE_GROUP),
            picked.release_group.as_ref().map(cider_core::MbId::as_str),
        );
        assert!(
            matches!(
                malformed,
                Err(cider_common::error::CiderError::BadRequest(_))
            ),
            "a malformed release group is a 400, got {malformed:?}",
        );
    }

    #[test]
    fn valid_mb_id_maps_to_add_artist() {
        let add = add_request("83d91898-7763-47d7-b03b-b92132375c47")
            .into_domain()
            .expect("valid");
        assert_eq!(3, add.metadata_profile_id);
        assert!(add.monitored);
    }

    #[test]
    fn malformed_mb_id_is_bad_request() {
        let err = add_request("not-a-uuid")
            .into_domain()
            .expect_err("rejects");
        assert!(matches!(
            err,
            cider_common::error::CiderError::BadRequest(_)
        ));
    }

    #[test]
    fn metadata_profile_round_trips_allowed_release_types() {
        let req = MetadataProfileRequest {
            name: "Custom".to_owned(),
            kind: "Standard".to_owned(),
            allowed_release_types: vec!["Album".to_owned(), "Ep".to_owned()],
        };
        let (name, kind, allowed) = req.into_parts().expect("valid");
        assert_eq!("Custom", name);
        assert_eq!(MetadataProfileKind::Standard, kind);
        assert_eq!(vec![ReleaseType::Album, ReleaseType::Ep], allowed);
    }

    #[test]
    fn invalid_release_type_string_is_unprocessable() {
        let req = MetadataProfileRequest {
            name: "Bad".to_owned(),
            kind: "Standard".to_owned(),
            allowed_release_types: vec!["Album".to_owned(), "Bogus".to_owned()],
        };
        let err = req.into_parts().expect_err("rejects bad release type");
        assert!(
            matches!(err, cider_common::error::CiderError::Unprocessable(_)),
            "an unknown release-type string must be a 422, got {err:?}",
        );
    }

    #[test]
    fn invalid_kind_string_is_bad_request() {
        let req = MetadataProfileRequest {
            name: "Bad".to_owned(),
            kind: "Nonsense".to_owned(),
            allowed_release_types: vec![],
        };
        let err = req.into_parts().expect_err("rejects bad kind");
        assert!(matches!(
            err,
            cider_common::error::CiderError::BadRequest(_)
        ));
    }
}
