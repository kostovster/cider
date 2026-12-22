//! The `/api/setup/status` admin surface — first-run onboarding progress plus
//! the persisted one-way wizard-completion latch.

use axum::Json;
use axum::extract::State;
use cider_common::error::CiderError;
use cider_core::Health;
use cider_storage::{MovieFilter, SeriesFilter, Storage};
use jiff::Timestamp;
use serde::Serialize;
use utoipa::ToSchema;

/// Onboarding progress as the first-run wizard reads it.
///
/// The flags are computed live from the current tables; `completed_at` is the
/// persisted latch. Wizard visibility derives from `completed_at` (done when
/// set) with the flags driving per-step done/pending state.
// allow-reason: the five booleans ARE the per-prerequisite wire contract the wizard branches on, not internal state a two-variant-enum refactor would model.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct SetupStatusView {
    /// At least one root folder exists.
    pub has_root_folder: bool,
    /// At least one download client is enabled and answering.
    pub has_download_client: bool,
    /// At least one enabled indexer exists.
    pub has_indexer: bool,
    /// At least one metadata-provider key is configured.
    pub has_metadata_provider: bool,
    /// The library holds at least one title (a movie or a series).
    pub has_titles: bool,
    /// When the operator finished or dismissed the wizard, Unix seconds, or
    /// `None` while it has never been completed. One-way: once set it is never
    /// cleared, so an emptied library does not resurrect the wizard.
    pub completed_at: Option<i64>,
}

async fn build_setup_status(storage: &Storage) -> Result<SetupStatusView, CiderError> {
    let has_root_folder = !storage.root_folders().list().await?.is_empty();

    // A client not read yet, or unhealthy, is not a working prerequisite.
    let has_download_client = storage
        .download_clients()
        .list()
        .await?
        .iter()
        .any(|client| client.enabled && client.health == Some(Health::Healthy));

    let has_indexer = storage
        .indexers()
        .list()
        .await?
        .iter()
        .any(|indexer| indexer.enabled);

    let metadata = storage.metadata_settings().get().await?;
    let has_metadata_provider =
        metadata.tmdb_api_key.is_some() || metadata.musicbrainz_user_agent.is_some();

    let has_titles = !storage
        .movies()
        .list(&MovieFilter::default())
        .await?
        .is_empty()
        || !storage
            .series()
            .list(&SeriesFilter::default())
            .await?
            .is_empty();

    let completed_at = storage.setup_settings().get().await?.completed_at;

    Ok(SetupStatusView {
        has_root_folder,
        has_download_client,
        has_indexer,
        has_metadata_provider,
        has_titles,
        completed_at,
    })
}

/// Report onboarding progress and the persisted completion latch.
#[utoipa::path(
    get, path = "/api/setup/status", tag = "setup",
    responses((status = 200, description = "Onboarding progress and the persisted completion flag", body = SetupStatusView)),
    security(("api_key" = []))
)]
pub async fn get_setup_status(
    State(storage): State<Storage>,
) -> Result<Json<SetupStatusView>, CiderError> {
    Ok(Json(build_setup_status(&storage).await?))
}

/// Latch the wizard as complete on finish or explicit dismiss.
///
/// One-way: the latch is stamped once and never cleared, so a later empty
/// library does not resurrect the wizard. Returns the current onboarding status.
#[utoipa::path(
    put, path = "/api/setup/status", tag = "setup",
    responses((status = 200, description = "Completion latched; current onboarding progress", body = SetupStatusView)),
    security(("api_key" = []))
)]
pub async fn complete_setup(
    State(storage): State<Storage>,
) -> Result<Json<SetupStatusView>, CiderError> {
    storage
        .setup_settings()
        .mark_complete(Timestamp::now().as_second())
        .await?;
    Ok(Json(build_setup_status(&storage).await?))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use super::build_setup_status;
    use cider_core::{DownloadClientAuthKind, DownloadClientKind, TrackerKind};
    use cider_storage::test_util::{self, TestStorage, at, storage};
    use cider_storage::{
        ClientVerdict, MetadataSettingsUpdate, NewDownloadClient, NewIndexer, NewMovie,
        NewRootFolder, Storage,
    };

    #[tokio::test]
    async fn fresh_install_reports_everything_incomplete() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let status = build_setup_status(&storage).await.expect("status");
        assert!(!status.has_root_folder);
        assert!(!status.has_download_client);
        assert!(!status.has_indexer);
        assert!(!status.has_metadata_provider);
        assert!(!status.has_titles);
        assert_eq!(None, status.completed_at);
        storage.close().await;
    }

    #[tokio::test]
    async fn root_folder_flips_its_flag() {
        let TestStorage { storage, dir: _dir } = storage().await;
        seed_root_folder(&storage).await;
        let status = build_setup_status(&storage).await.expect("status");
        assert!(status.has_root_folder);
        // No other prerequisite is satisfied by adding a root folder alone.
        assert!(!status.has_download_client);
        assert!(!status.has_indexer);
        assert!(!status.has_titles);
        storage.close().await;
    }

    #[tokio::test]
    async fn enabled_indexer_flips_its_flag() {
        let TestStorage { storage, dir: _dir } = storage().await;
        storage
            .indexers()
            .create(&NewIndexer {
                name: "nz".to_owned(),
                kind: TrackerKind::Newznab,
                url: "https://indexer.example".to_owned(),
                auth: cider_core::IndexerAuth::None,
                categories: test_util::categories(&[2040]),
                enabled: true,
                priority: 10,
                timeout_secs: None,
                created_at: 1,
            })
            .await
            .expect("indexer");
        let status = build_setup_status(&storage).await.expect("status");
        assert!(status.has_indexer);
        storage.close().await;
    }

    #[tokio::test]
    async fn disabled_indexer_does_not_flip_the_flag() {
        let TestStorage { storage, dir: _dir } = storage().await;
        storage
            .indexers()
            .create(&NewIndexer {
                name: "nz".to_owned(),
                kind: TrackerKind::Newznab,
                url: "https://indexer.example".to_owned(),
                auth: cider_core::IndexerAuth::None,
                categories: test_util::categories(&[2040]),
                enabled: false,
                priority: 10,
                timeout_secs: None,
                created_at: 1,
            })
            .await
            .expect("indexer");
        let status = build_setup_status(&storage).await.expect("status");
        assert!(
            !status.has_indexer,
            "a disabled indexer is not a prerequisite"
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn download_client_requires_enabled_and_healthy() {
        let TestStorage { storage, dir: _dir } = storage().await;
        // Enabled but never probed → health is NULL → not yet a prerequisite.
        let client = storage
            .download_clients()
            .create(&NewDownloadClient {
                name: "qbit".to_owned(),
                kind: DownloadClientKind::Qbittorrent,
                url: "https://dc.example".to_owned(),
                auth_kind: DownloadClientAuthKind::Subnet,
                username: None,
                password: None,
                path_mappings: Vec::new(),
                downloads_dir: None,
                enabled: true,
                created_at: 1,
            })
            .await
            .expect("client");
        let unprobed = build_setup_status(&storage).await.expect("status");
        assert!(
            !unprobed.has_download_client,
            "an enabled but unprobed client is not yet healthy",
        );

        // A healthy probe flips it.
        storage
            .download_clients()
            .update_health(client.id, &ClientVerdict::Healthy, 2)
            .await
            .expect("health");
        let healthy = build_setup_status(&storage).await.expect("status");
        assert!(healthy.has_download_client);

        // An unhealthy probe takes it back down.
        storage
            .download_clients()
            .update_health(
                client.id,
                &ClientVerdict::Unread {
                    reason: "connection refused".to_owned(),
                },
                3,
            )
            .await
            .expect("health");
        let unhealthy = build_setup_status(&storage).await.expect("status");
        assert!(!unhealthy.has_download_client);
        storage.close().await;
    }

    #[tokio::test]
    async fn a_client_the_poll_read_counts_as_connected() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let client = storage
            .download_clients()
            .create(&test_util::new_download_client(
                "qbit",
                DownloadClientKind::Qbittorrent,
                "https://dc.example",
            ))
            .await
            .expect("client");

        storage
            .download_clients()
            .note_answered(client.id, 2)
            .await
            .expect("the read is noted");

        let status = build_setup_status(&storage).await.expect("status");
        assert!(
            status.has_download_client,
            "a client saved without a Test is connected once cider read it"
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn metadata_provider_flips_its_flag() {
        let TestStorage { storage, dir: _dir } = storage().await;
        storage
            .metadata_settings()
            .put(
                &MetadataSettingsUpdate {
                    tmdb_api_key: Some("a-tmdb-key".to_owned()),
                    tmdb_region: "US".to_owned(),
                    musicbrainz_user_agent: None,
                },
                1,
            )
            .await
            .expect("metadata");
        let status = build_setup_status(&storage).await.expect("status");
        assert!(status.has_metadata_provider);
        storage.close().await;
    }

    #[tokio::test]
    async fn a_title_flips_its_flag() {
        let TestStorage { storage, dir: _dir } = storage().await;
        seed_one_movie(&storage).await;
        let status = build_setup_status(&storage).await.expect("status");
        assert!(status.has_titles);
        storage.close().await;
    }

    #[tokio::test]
    async fn completion_latch_surfaces_and_is_one_way() {
        let TestStorage { storage, dir: _dir } = storage().await;
        storage
            .setup_settings()
            .mark_complete(1_700_000_000)
            .await
            .expect("mark");
        let status = build_setup_status(&storage).await.expect("status");
        assert_eq!(Some(1_700_000_000), status.completed_at);

        // An emptied library does not resurrect the wizard: the latch persists
        // even with every prerequisite still false.
        assert!(!status.has_root_folder);
        assert!(!status.has_titles);
        storage.close().await;
    }

    async fn seed_root_folder(storage: &Storage) -> i64 {
        storage
            .root_folders()
            .create(&NewRootFolder {
                path: std::env::temp_dir().to_string_lossy().into_owned(),
                media_type: cider_core::MediaType::Movies,
                created_at: at(1),
            })
            .await
            .expect("root folder")
            .id
    }

    async fn seed_one_movie(storage: &Storage) {
        let root_folder_id = seed_root_folder(storage).await;
        let profile = storage
            .quality_profiles()
            .list()
            .await
            .expect("profiles")
            .into_iter()
            .find(|p| p.profile.media_type == cider_core::MediaType::Movies)
            .expect("seeded movie quality profile");
        storage
            .movies()
            .create(&NewMovie {
                tmdb_id: cider_core::TmdbId::try_from(550_u32).expect("tmdb"),
                imdb_id: None,
                title: "Fight Club".to_owned(),
                original_title: None,
                original_language: None,
                year: Some(1999),
                runtime_minutes: None,
                overview: None,
                genres: Vec::new(),
                poster_url: None,
                backdrop_url: None,
                monitored: true,
                root_folder_id,
                quality_profile_id: profile.id,
                in_cinemas_at: None,
                digital_release_at: None,
                physical_release_at: None,
                added_at: at(1),
            })
            .await
            .expect("movie");
    }
}
