use std::collections::BTreeSet;

#[cfg(feature = "crypto")]
use cider_core::{
    ApiKeyCredential, DownloadClientAuthKind, DownloadClientKind, IndexerAuth, TrackerKind,
};
use cider_core::{
    GrabStatus, MediaType, ProfileLanguage, QualityProfile, QualityTier, Series, SeriesStatus,
    TmdbId, TvdbId,
};
use jiff::Timestamp;

use crate::repo::{
    GrabbedBy, NewArtist, NewEpisodeFile, NewGrab, NewMovie, NewMovieFile, NewQualityProfile,
    NewRootFolder, NewSeries, NewTrackFile, SeriesMetadataPatch,
};
#[cfg(feature = "crypto")]
use crate::repo::{NewDownloadClient, NewIndexer};
use crate::storage::Storage;

/// A stored root folder and quality profile a title can be placed under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement {
    pub root_folder_id: i64,
    pub quality_profile_id: i64,
}

impl Placement {
    /// Store a root folder at `root_path` of `profile`'s media type and
    /// `profile`, both created at second 1.
    pub async fn seed(storage: &Storage, root_path: &str, profile: QualityProfile) -> Self {
        let root_folder_id = seed_root_folder(storage, root_path, profile.media_type).await;
        let quality_profile_id = seed_quality_profile(storage, profile).await;
        Self {
            root_folder_id,
            quality_profile_id,
        }
    }

    /// Store a root folder at `root_path`, created at second 1, beside the
    /// first quality profile of `media_type` the migrations seed.
    pub async fn on_seeded_profile(
        storage: &Storage,
        media_type: MediaType,
        root_path: &str,
    ) -> Self {
        let root_folder_id = seed_root_folder(storage, root_path, media_type).await;
        let quality_profile_id = storage
            .quality_profiles()
            .list()
            .await
            .expect("the quality profiles read")
            .into_iter()
            .find(|profile| profile.profile.media_type == media_type)
            .expect("the migrations seed a quality profile of every media type")
            .id;
        Self {
            root_folder_id,
            quality_profile_id,
        }
    }
}

/// A profile allowing exactly `preferred_order`, in that order, with upgrades
/// on and any release language.
pub fn quality_profile(
    name: &str,
    media_type: MediaType,
    preferred_order: &[QualityTier],
    cutoff: QualityTier,
) -> QualityProfile {
    QualityProfile {
        name: name.to_owned(),
        media_type,
        allowed: preferred_order.iter().copied().collect::<BTreeSet<_>>(),
        preferred_order: preferred_order.to_vec(),
        upgrade_allowed: true,
        cutoff,
        language: ProfileLanguage::Any,
    }
}

/// Store a root folder at `path`, created at second 1; answers its id.
pub async fn seed_root_folder(storage: &Storage, path: &str, media_type: MediaType) -> i64 {
    storage
        .root_folders()
        .create(&NewRootFolder {
            path: path.to_owned(),
            media_type,
            created_at: super::at(1),
        })
        .await
        .expect("the root folder is seeded")
        .id
}

/// Store `profile`, created at second 1; answers its id.
pub async fn seed_quality_profile(storage: &Storage, profile: QualityProfile) -> i64 {
    storage
        .quality_profiles()
        .create(&NewQualityProfile {
            profile,
            created_at: super::at(1),
        })
        .await
        .expect("the quality profile is seeded")
        .id
}

/// A monitored movie under `placement`, added at second 1, carrying no
/// optional field.
pub fn new_movie(tmdb: u32, title: &str, placement: Placement) -> NewMovie {
    NewMovie {
        tmdb_id: TmdbId::try_from(tmdb).expect("a test's TMDB id is valid"),
        imdb_id: None,
        title: title.to_owned(),
        original_title: None,
        original_language: None,
        year: None,
        runtime_minutes: None,
        overview: None,
        genres: Vec::new(),
        poster_url: None,
        backdrop_url: None,
        monitored: true,
        root_folder_id: placement.root_folder_id,
        quality_profile_id: placement.quality_profile_id,
        in_cinemas_at: None,
        digital_release_at: None,
        physical_release_at: None,
        added_at: super::at(1),
    }
}

/// A continuing series under `placement`, added at second 1, carrying no
/// optional field.
pub fn new_series(tvdb: u32, title: &str, placement: Placement) -> NewSeries {
    NewSeries {
        tvdb_id: TvdbId::try_from(tvdb).expect("a test's TVDB id is valid"),
        tmdb_id: None,
        imdb_id: None,
        title: title.to_owned(),
        original_title: None,
        original_language: None,
        year: None,
        status: SeriesStatus::Continuing,
        overview: None,
        network: None,
        poster_url: None,
        backdrop_url: None,
        quality_profile_id: placement.quality_profile_id,
        root_folder_id: placement.root_folder_id,
        path: None,
        added_at: super::at(1),
    }
}

/// What the provider says of `series` when it says what is stored.
#[must_use]
pub fn metadata_of(series: &Series) -> SeriesMetadataPatch {
    SeriesMetadataPatch {
        imdb_id: series.imdb_id.clone(),
        title: series.title.clone(),
        original_title: series.original_title.clone(),
        original_language: series.original_language.clone(),
        year: series.year,
        status: series.status,
        overview: series.overview.clone(),
        network: series.network.clone(),
        poster_url: series.poster_url.clone(),
        backdrop_url: series.backdrop_url.clone(),
    }
}

/// An artist named and sorted `name` under `placement` and metadata profile
/// `metadata_profile_id`, added at second 1, carrying no optional field.
pub fn new_artist(name: &str, placement: Placement, metadata_profile_id: i64) -> NewArtist {
    NewArtist {
        mb_id: None,
        name: name.to_owned(),
        sort_name: name.to_owned(),
        country: None,
        genres: Vec::new(),
        metadata_profile_id,
        quality_profile_id: placement.quality_profile_id,
        root_folder_id: placement.root_folder_id,
        path: None,
        added_at: super::at(1),
    }
}

/// An open grab of `release_id`, titled `title`, on download client 1 at
/// `grabbed_at`, naming no handle, indexer or title.
pub fn new_grab(release_id: &str, title: &str, grabbed_at: i64) -> NewGrab {
    NewGrab {
        release_id: release_id.to_owned(),
        title: title.to_owned(),
        indexer: None,
        download_client: 1,
        external_id: None,
        target: None,
        media_target: None,
        by: GrabbedBy::Cider,
        status: GrabStatus::Grabbed,
        grabbed_at,
    }
}

/// An enabled indexer of `kind` named `name` at `url`, keyed `k`, queried for
/// the Newznab `categories` in order, at priority 0 with no timeout override,
/// created at second 1.
#[cfg(feature = "crypto")]
pub fn new_indexer(name: &str, kind: TrackerKind, url: &str, categories: &[u16]) -> NewIndexer {
    NewIndexer {
        name: name.to_owned(),
        kind,
        url: url.to_owned(),
        auth: IndexerAuth::ApiKey(ApiKeyCredential::new("k".to_owned())),
        categories: super::categories(categories),
        enabled: true,
        priority: 0,
        timeout_secs: None,
        created_at: 1,
    }
}

/// An enabled download client of `kind` named `name` at `url`, trusted by
/// subnet, with no path mapping or downloads directory, created at second 1.
#[cfg(feature = "crypto")]
pub fn new_download_client(name: &str, kind: DownloadClientKind, url: &str) -> NewDownloadClient {
    NewDownloadClient {
        name: name.to_owned(),
        kind,
        url: url.to_owned(),
        auth_kind: DownloadClientAuthKind::Subnet,
        username: None,
        password: None,
        path_mappings: Vec::new(),
        downloads_dir: None,
        enabled: true,
        created_at: 1,
    }
}

/// A `movie_files` row for `movie_id` at `path`, linked to no grab.
#[must_use]
pub const fn movie_file(
    movie_id: i64,
    path: String,
    size_bytes: u64,
    quality: QualityTier,
    added_at: Timestamp,
) -> NewMovieFile {
    NewMovieFile {
        movie_id,
        path,
        size_bytes,
        quality,
        added_at,
        grab_id: None,
    }
}

/// An `episode_files` row at `path`, linked to no grab, backing no episode until
/// attached.
#[must_use]
pub const fn episode_file(
    path: String,
    size_bytes: u64,
    quality: Option<QualityTier>,
    parsed: Option<String>,
    imported_at: Timestamp,
) -> NewEpisodeFile {
    NewEpisodeFile {
        path,
        size_bytes,
        quality,
        parsed,
        imported_at,
        grab_id: None,
    }
}

/// A `track_files` row for `track_id` at `path`, linked to no grab.
#[must_use]
pub const fn track_file(
    track_id: i64,
    path: String,
    size_bytes: u64,
    quality: Option<QualityTier>,
    parsed: Option<String>,
    imported_at: Timestamp,
) -> NewTrackFile {
    NewTrackFile {
        track_id,
        path,
        size_bytes,
        quality,
        parsed,
        imported_at,
        grab_id: None,
    }
}
