//! Axum app, utoipa OpenAPI scaffold, rust-embed SPA fallback.
//!
//! Top-level entry point is [`router::build_router`].

pub mod acquisition_routes;
pub mod activity_routes;
pub mod artwork;
pub mod auth;
pub mod auth_routes;
pub mod blocklist_routes;
pub mod calendar_routes;
mod change;
mod client_queues;
pub mod config_routes;
pub mod cookies;
pub mod credential_probe;
pub mod file_delete;
pub mod folder;
pub mod fs_routes;
pub mod grab;
mod hardlinks;
mod home_routes;
mod import_error;
mod library_media;
mod library_ref;
mod library_search_routes;
pub mod library_state;
pub mod me_routes;
pub mod movie_routes;
mod music_folders;
pub mod music_routes;
pub mod openapi;
mod operator_routes;
pub mod ready;
pub mod request_routes;
pub mod restart;
pub mod router;
mod scan_live;
pub mod search_missing;
pub mod search_routes;
pub mod series_routes;
pub mod spa;
pub mod state;
mod subtitles_live;
#[cfg(feature = "test-util")]
pub mod test_util;
pub mod time;
mod title_writes;
pub mod trust;
pub mod user_routes;
pub mod version;
pub mod webhook_bus;
pub mod ws;

pub use artwork::ArtworkCache;
pub use client_queues::{ClientQueue, ClientQueues};
pub use config_routes::browse_settings::{BrowseSettingsView, UpdateBrowseSettingsRequest};
pub use config_routes::cleanup::{
    CleanupAccount, CleanupEpisode, CleanupError, CleanupMovie, CleanupPort, CleanupReport,
    CleanupRunMode, ManualCleanupRun, NullCleanup, WatchAccounts,
};
pub use config_routes::download_settings::{DownloadSettingsView, UpdateDownloadSettingsRequest};
pub use config_routes::indexer_settings::{IndexerSettingsView, UpdateIndexerSettingsRequest};
pub use config_routes::library_scan::port::{
    AdoptionOutcome, NullScanReviewExecutor, ReviewSearch, ScanReviewError, ScanReviewExecutor,
};
pub use config_routes::library_scan::view::{
    Agreement, AlbumAdoption, FileTagsView, FolderView, MatchWhy, REVIEW_FILES_LISTED,
    ReviewCandidate, ReviewDecisionRequest, ReviewDecisionView, ReviewFileView, ReviewFilesView,
    ReviewItemView, ReviewPage, ReviewPageParams, ReviewRefusalView, ScanStatusView,
    UnrecordedCause, UnrecordedFile, YearAgreement,
};
pub use config_routes::library_settings::{LibrarySettingsView, UpdateLibrarySettingsRequest};
pub use config_routes::metadata_settings::{MetadataSettingsView, UpdateMetadataSettingsRequest};
pub use config_routes::plex_settings::{PlexSettingsView, UpdatePlexSettingsRequest};
pub use config_routes::reconcile_settings::{
    ReconcileSettingsView, UpdateReconcileSettingsRequest,
};
pub use config_routes::security_status::{PepperStatusView, SecurityStatusView};
pub use config_routes::setup_status::SetupStatusView;
pub use config_routes::subtitle_settings::{
    SubtitleSample, SubtitleSettingsView, SubtitleTestResult, UpdateSubtitleSettingsRequest,
};
pub use config_routes::webhooks_settings::{UpdateWebhooksSettingsRequest, WebhooksSettingsView};
pub use credential_probe::{CredentialProbe, NoopProbe, ProbeError};
pub use hardlinks::{HardlinkCheck, HardlinkVerdict, Hardlinks};
pub use library_media::{LibraryMediaView, MissingSetting};
pub use library_state::LibraryStateView;
pub use movie_routes::MovieLibrary;
pub use music_folders::{LeftOutFolder, LeftOutReason, MusicFolders};
pub use music_routes::ArtistLibrary;
pub use music_routes::port::{AddArtist, AlbumDetail, ArtistDetail, ArtistListFilter, ArtistPatch};
pub use openapi::ApiDoc;
pub use request_routes::{BrowseError, BrowseProvider, RequestOps};
pub use restart::RestartTrigger;
pub use router::{RouterDeps, build_router};
pub use scan_live::{NamingView, RootWalk, ScanDeferral, ScanLive, ScanRootProgress, ScanRootView};
pub use search_missing::{SearchMissingSummary, SearchMissingView};
pub use series_routes::{
    AddSeries, SeasonMonitor, SeriesDetail, SeriesLibrary, SeriesPatch, SeriesSource,
};
pub use spa::spa_embedded;
pub use state::{ApiKeyVerifier, ApiState, SecurityStatus};
pub use subtitles_live::{
    SubtitleLanguageCountView, SubtitleLanguageView, SubtitleModelsView, SubtitleStageView,
    SubtitlesLive, SubtitlesNow, SubtitlesView,
};
pub use trust::{TrustConfig, TrustConfigError};
pub use webhook_bus::{live_subscribers, refresh_subscribers};
pub use ws::{EventHub, ScanProgressPayload, ServerEvent};
