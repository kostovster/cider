//! The `/api/setup/status` admin surface — first-run onboarding progress plus
//! the persisted one-way wizard-completion latch — and what an installation
//! still lacks, which Home lists.

use axum::Json;
use axum::extract::State;
use axum::routing::get;
use cider_common::error::CiderError;
use cider_core::{Health, MediaType};
use cider_storage::Storage;
use jiff::Timestamp;
use serde::Serialize;
use utoipa::ToSchema;

use crate::library_media::MissingSetting;
use crate::operator_routes::OperatorRoutes;

const ROUTE_SETUP_STATUS: &str = "/api/setup/status";

/// Onboarding progress as the first-run wizard and Home's welcome read it.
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
    /// At least one download client is enabled and healthy.
    pub has_download_client: bool,
    /// At least one enabled indexer exists.
    pub has_indexer: bool,
    /// A TMDB API key is set, which movies and series need.
    pub has_tmdb_key: bool,
    /// A MusicBrainz contact is set, which music needs.
    pub has_musicbrainz_contact: bool,
    /// When the operator finished or dismissed the wizard, Unix seconds, or
    /// `None` while it has never been completed. One-way: once set it is never
    /// cleared, so an emptied library does not resurrect the wizard.
    pub completed_at: Option<i64>,
}

/// Something an installation lacks and cannot work without.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SetupGapView {
    /// No root folder: nowhere to put files.
    RootFolder,
    /// No TMDB API key, with a movies or series folder or with no folder at all.
    TmdbApiKey,
    /// No MusicBrainz contact, with a music folder.
    MusicbrainzUserAgent,
    /// No enabled download client.
    DownloadClient,
    /// No enabled indexer.
    Indexer,
}

impl SetupGapView {
    pub(crate) const fn setting(self) -> Option<MissingSetting> {
        match self {
            Self::TmdbApiKey => Some(MissingSetting::TmdbApiKey),
            Self::MusicbrainzUserAgent => Some(MissingSetting::MusicbrainzUserAgent),
            Self::RootFolder | Self::DownloadClient | Self::Indexer => None,
        }
    }
}

#[derive(Debug)]
pub(crate) struct SetupFacts {
    root_media: Vec<MediaType>,
    missing_settings: Vec<MissingSetting>,
    enabled_clients: Vec<Option<Health>>,
    has_indexer: bool,
}

impl SetupFacts {
    pub(crate) async fn read(storage: &Storage) -> Result<Self, CiderError> {
        let root_media = storage
            .root_folders()
            .list()
            .await?
            .into_iter()
            .map(|folder| folder.media_type)
            .collect();
        let metadata = storage.metadata_settings().get().await?;
        let missing_settings = [
            (metadata.tmdb_api_key.is_none(), MissingSetting::TmdbApiKey),
            (
                metadata.musicbrainz_user_agent.is_none(),
                MissingSetting::MusicbrainzUserAgent,
            ),
        ]
        .into_iter()
        .filter_map(|(missing, setting)| missing.then_some(setting))
        .collect();
        let enabled_clients = storage
            .download_clients()
            .enabled()
            .await?
            .into_iter()
            .map(|client| client.health)
            .collect();
        Ok(Self {
            root_media,
            missing_settings,
            enabled_clients,
            // Never the indexers' own list: one with a bad stored category must not fail Home.
            has_indexer: storage.indexers().any_enabled().await?,
        })
    }

    // In the order Home lists them.
    pub(crate) fn gaps(&self) -> Vec<SetupGapView> {
        let no_folder = self.root_media.is_empty();
        let video = self
            .root_media
            .iter()
            .any(|media| matches!(media, MediaType::Movies | MediaType::Tv));
        [
            (no_folder, SetupGapView::RootFolder),
            (
                self.lacks(MissingSetting::TmdbApiKey) && (video || no_folder),
                SetupGapView::TmdbApiKey,
            ),
            (
                self.lacks(MissingSetting::MusicbrainzUserAgent)
                    && self.root_media.contains(&MediaType::Music),
                SetupGapView::MusicbrainzUserAgent,
            ),
            (
                self.enabled_clients.is_empty(),
                SetupGapView::DownloadClient,
            ),
            (!self.has_indexer, SetupGapView::Indexer),
        ]
        .into_iter()
        .filter_map(|(missing, gap)| missing.then_some(gap))
        .collect()
    }

    fn lacks(&self, setting: MissingSetting) -> bool {
        self.missing_settings.contains(&setting)
    }

    fn status(&self, completed_at: Option<i64>) -> SetupStatusView {
        SetupStatusView {
            has_root_folder: !self.root_media.is_empty(),
            // A client not read yet, or unhealthy, is not a working prerequisite.
            has_download_client: self.enabled_clients.contains(&Some(Health::Healthy)),
            has_indexer: self.has_indexer,
            has_tmdb_key: !self.lacks(MissingSetting::TmdbApiKey),
            has_musicbrainz_contact: !self.lacks(MissingSetting::MusicbrainzUserAgent),
            completed_at,
        }
    }
}

async fn build_setup_status(storage: &Storage) -> Result<SetupStatusView, CiderError> {
    let completed_at = storage.setup_settings().get().await?.completed_at;
    Ok(SetupFacts::read(storage).await?.status(completed_at))
}

pub(super) fn operator_routes() -> OperatorRoutes {
    OperatorRoutes::default().route(
        ROUTE_SETUP_STATUS,
        get(get_setup_status).put(complete_setup),
    )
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
    use super::{SetupFacts, SetupGapView, SetupStatusView, build_setup_status};
    use crate::library_media::MissingSetting;
    use cider_core::{DownloadClientKind, Health, MediaType, TrackerKind};
    use cider_storage::test_util::{self, TestStorage, storage};
    use cider_storage::{
        ClientVerdict, DownloadClientUpdate, MetadataSettingsUpdate, NewIndexer, Storage,
    };

    const FRESH: SetupStatusView = SetupStatusView {
        has_root_folder: false,
        has_download_client: false,
        has_indexer: false,
        has_tmdb_key: false,
        has_musicbrainz_contact: false,
        completed_at: None,
    };

    async fn status(storage: &Storage) -> SetupStatusView {
        build_setup_status(storage).await.expect("status")
    }

    async fn gaps(storage: &Storage) -> Vec<SetupGapView> {
        SetupFacts::read(storage).await.expect("facts").gaps()
    }

    #[tokio::test]
    async fn a_fresh_install_reports_everything_incomplete() {
        let TestStorage { storage, dir: _dir } = storage().await;
        assert_eq!(FRESH, status(&storage).await);
        storage.close().await;
    }

    #[tokio::test]
    async fn a_root_folder_flips_its_flag_alone() {
        let TestStorage { storage, dir: _dir } = storage().await;
        test_util::seed_root_folder(&storage, "/movies", MediaType::Movies).await;
        assert_eq!(
            SetupStatusView {
                has_root_folder: true,
                ..FRESH
            },
            status(&storage).await
        );
        storage.close().await;
    }

    async fn seed_indexer(storage: &Storage, enabled: bool) {
        storage
            .indexers()
            .create(&NewIndexer {
                name: "nz".to_owned(),
                kind: TrackerKind::Newznab,
                url: "https://indexer.example".to_owned(),
                auth: cider_core::IndexerAuth::None,
                categories: test_util::categories(&[2040]),
                enabled,
                priority: 10,
                timeout_secs: None,
                created_at: 1,
            })
            .await
            .expect("indexer");
    }

    #[tokio::test]
    async fn only_an_enabled_indexer_is_set_up() {
        for enabled in [true, false] {
            let TestStorage { storage, dir: _dir } = storage().await;
            seed_indexer(&storage, enabled).await;
            assert_eq!(
                (enabled, !enabled),
                (
                    status(&storage).await.has_indexer,
                    gaps(&storage).await.contains(&SetupGapView::Indexer),
                ),
                "enabled: {enabled}"
            );
            storage.close().await;
        }
    }

    #[tokio::test]
    async fn a_client_must_answer_for_the_wizard_and_only_exist_for_the_gap() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let clients = storage.download_clients();
        let client = clients
            .create(&test_util::new_download_client(
                "qbit",
                DownloadClientKind::Qbittorrent,
                "https://dc.example",
            ))
            .await
            .expect("client");
        let seen = async || {
            (
                status(&storage).await.has_download_client,
                gaps(&storage).await.contains(&SetupGapView::DownloadClient),
            )
        };

        assert_eq!((false, false), seen().await, "not read yet");

        clients
            .update_health(client.id, &ClientVerdict::Healthy, 2)
            .await
            .expect("health");
        assert_eq!((true, false), seen().await, "a passed Test");

        clients
            .update_health(
                client.id,
                &ClientVerdict::Unread {
                    reason: "connection refused".to_owned(),
                },
                3,
            )
            .await
            .expect("health");
        assert_eq!((false, false), seen().await, "it stopped answering");

        clients.note_answered(client.id, 4).await.expect("a read");
        assert_eq!((true, false), seen().await, "cider read it, no Test needed");

        clients
            .update(
                client.id,
                &DownloadClientUpdate {
                    enabled: Some(false),
                    ..DownloadClientUpdate::default()
                },
                5,
            )
            .await
            .expect("disable");
        assert_eq!((false, true), seen().await, "switched off");
        storage.close().await;
    }

    #[tokio::test]
    async fn each_metadata_setting_flips_its_own_flag() {
        for (tmdb, musicbrainz) in [(true, false), (false, true), (true, true)] {
            let TestStorage { storage, dir: _dir } = storage().await;
            storage
                .metadata_settings()
                .put(
                    &MetadataSettingsUpdate {
                        tmdb_api_key: tmdb.then(|| "a-tmdb-key".to_owned()),
                        tmdb_region: "US".to_owned(),
                        musicbrainz_user_agent: musicbrainz
                            .then(|| "cider/1.0 (me@example.test)".to_owned()),
                    },
                    1,
                )
                .await
                .expect("metadata");
            assert_eq!(
                SetupStatusView {
                    has_tmdb_key: tmdb,
                    has_musicbrainz_contact: musicbrainz,
                    ..FRESH
                },
                status(&storage).await
            );
            storage.close().await;
        }
    }

    #[tokio::test]
    async fn completion_latch_surfaces_and_is_one_way() {
        let TestStorage { storage, dir: _dir } = storage().await;
        storage
            .setup_settings()
            .mark_complete(1_700_000_000)
            .await
            .expect("mark");
        assert_eq!(
            SetupStatusView {
                completed_at: Some(1_700_000_000),
                ..FRESH
            },
            status(&storage).await,
            "an emptied library does not resurrect the wizard"
        );
        storage.close().await;
    }

    #[test]
    fn an_installation_lacks_only_what_its_folders_need() {
        use MissingSetting::{MusicbrainzUserAgent, TmdbApiKey};
        use SetupGapView as Gap;

        let both = [TmdbApiKey, MusicbrainzUserAgent];
        for (case, root_media, missing_settings, expected) in [
            (
                "fresh",
                vec![],
                both.to_vec(),
                vec![Gap::RootFolder, Gap::TmdbApiKey],
            ),
            (
                "movies only",
                vec![MediaType::Movies],
                both.to_vec(),
                vec![Gap::TmdbApiKey],
            ),
            (
                "series only",
                vec![MediaType::Tv],
                both.to_vec(),
                vec![Gap::TmdbApiKey],
            ),
            (
                "music only",
                vec![MediaType::Music],
                both.to_vec(),
                vec![Gap::MusicbrainzUserAgent],
            ),
            (
                "movies and music",
                vec![MediaType::Movies, MediaType::Music],
                both.to_vec(),
                vec![Gap::TmdbApiKey, Gap::MusicbrainzUserAgent],
            ),
            (
                "movies with a key",
                vec![MediaType::Movies],
                vec![MusicbrainzUserAgent],
                vec![],
            ),
            (
                "all set",
                vec![MediaType::Movies, MediaType::Tv, MediaType::Music],
                vec![],
                vec![],
            ),
        ] {
            let facts = SetupFacts {
                root_media: root_media.clone(),
                missing_settings: missing_settings.clone(),
                enabled_clients: vec![Some(Health::Unhealthy)],
                has_indexer: true,
            };
            assert_eq!(expected, facts.gaps(), "{case}");

            let unconnected = SetupFacts {
                enabled_clients: vec![],
                has_indexer: false,
                ..facts
            };
            let expected = [expected, vec![Gap::DownloadClient, Gap::Indexer]].concat();
            assert_eq!(expected, unconnected.gaps(), "{case}, nothing connected");
        }
    }
}
