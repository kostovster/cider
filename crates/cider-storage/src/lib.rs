//! Persistence layer — SQLite via sqlx.
//!
//! [`Storage`] is the public entry point: it opens the pool with the
//! PRAGMAs, runs the embedded migrations, and hands out repos.
//! The [`pool`] module is retained as public API only because the HTTP
//! layer uses [`Pool`] as its Axum state type; new persistence consumers
//! go through [`Storage`] and the [`repo`] types, never the pool directly.

#[cfg(feature = "auth")]
pub mod auth;
pub mod config;
pub mod error;
mod grab_gate;
pub mod migrate;
pub mod pool;
mod redact;
pub mod repo;
pub mod storage;
// Public as a module: `cider_storage::test_util` is the name tests cite, and a
// flat `storage` re-export would sit beside `pub mod storage`.
#[cfg(any(test, feature = "test-util"))]
pub mod test_util;
pub mod where_builder;

pub use config::{DB_FILE_NAME, StorageConfig};
pub use error::StorageError;
pub use grab_gate::{GrabClaim, GrabRegistration, SettledGrabs};
pub use migrate::{MIGRATOR, run as run_migrations};
pub use pool::Pool;
pub use redact::ClientReportedError;
pub use repo::{
    ActiveRequest, ActivityEventRepo, ActivitySubject, ActivitySubjectKind, AlbumCounts,
    AlbumEntry, AlbumEvent, AlbumFileAggregate, AlbumFileCounts, AlbumFill, AlbumMerge,
    AlbumRelease, AlbumRepo, AlbumTrackFacets, AlbumTracks, AlbumUpdate, AlbumWithArtist,
    AliasRefusal, AliasWrite, AnswerCache, ApiKeyRecord, ApiKeyRepo, ArtistRepo, ArtistUpdate,
    ArtistWrite, AutoUnmonitorReason, BlocklistEntry, BlocklistKind, BlocklistRepo,
    BlocklistSnapshot, BrowseSettings, BrowseSettingsRepo, BrowseSettingsUpdate, CalendarEpisode,
    CleanupRunRecord, CleanupRunRepo, CleanupSettings, CleanupSettingsRepo, CleanupSettingsUpdate,
    ConsecutiveFailures, CopySettled, Coverage, CoveredFile, CutoffRepo, CutoffSweep,
    DecideOutcome, DialEdit, DownloadHoldRepo, DownloadSettings, DownloadSettingsRepo,
    DownloadSettingsUpdate, DueDiscography, EditionRewrite, EditionTrack, EntryGrab,
    EpisodeCopyChange, EpisodeFailure, EpisodeFileRepo, EpisodeGrabCoverage, EpisodeHistoryRepo,
    EpisodeRefile, EpisodeRelocation, EpisodeRepo, EpisodeUnlink, EpisodeUpdate, EpisodeWithFile,
    FileAdoption, FolderOwnFile, GrabHistoryRepo, GrabOutcomes, GrabOutcomesByTarget, GrabRecord,
    GrabRefusal, GrabRefusalRepo, GrabTarget, GrabTrack, GrabTrackRepo, GrabbedBy,
    GrabbedEpisodeFile, HeldDownload, HeldEpisodeFile, HoldingAlbum, IndexerHealthSettings,
    IndexerHealthSettingsRepo, IndexerHealthSettingsUpdate, IndexerSearchOutcome,
    IndexerSearchOutcomeRepo, IndexerStreak, Judge, JudgedRelease, KEY_OWNER_PASSWORD_HASH,
    KeptTrack, LibraryTitleKind, LibraryTitleRepo, MatcherVersion, MetadataProfileRepo,
    MovieCopyChange, MovieFailure, MovieFileRepo, MovieHistoryRepo, MovieMetadataPatch,
    MovieRelocation, MovieRepo, MovieTitleKey, MovieUpdate, NamedTitle, NewAlbum, NewArtist,
    NewBlocklistEntry, NewCleanupRun, NewEpisode, NewEpisodeFile, NewEpisodeHistory,
    NewEpisodeImport, NewGrab, NewGrabRefusal, NewGrabTrack, NewMetadataProfile, NewMovie,
    NewMovieFile, NewMovieHistory, NewMovieImport, NewQualityProfile, NewRequest, NewRootFolder,
    NewSeason, NewSeasonWithEpisodes, NewSeries, NewSession, NewTrack, NewTrackFile,
    NewTrackHistory, NextAiring, OneWorkPair, OpenDownload, OpenGrabTarget, OwnedFiles,
    PlannedTrack, ProbeReport, ProbeVerdict, Prober, ProfileReferenceCounts, QualityProfileRecord,
    QualityProfileRepo, QualityProfileUpdate, REMOVED_AFTER_WATCHING, Reassignment,
    ReconcileSettings, ReconcileSettingsRepo, ReconcileSettingsUpdate, RecordedEpisodeImport,
    RecordedMovieImport, RecordingFile, Refile, Refusal, RejudgedSet, Relocation,
    RemovedAfterWatching, Replacement, RequestDecision, RequestRepo, RetryScope,
    RootFolderDeletion, RootFolderRepo, RootFolderStats, RootFolderUse, SearchCycle, SearchDial,
    SearchEnd, SearchOutcomeKind, SearchOutcomeReason, SeasonEpisodeCounts, SeasonRepo,
    SeriesEpisodeCounts, SeriesListFacets, SeriesMetadataPatch, SeriesMonitoredCounts, SeriesRepo,
    SeriesUpdate, SessionRecord, SessionRepo, SetAsideFile, SettledEpisodeCopy, SettledMovieCopy,
    SettledUnit, SetupSettings, SetupSettingsRepo, SitOut, SitOutChange, SitOutDetail, SitOutNote,
    SitOutRepo, SoulseekExpectationRepo, SourceCause, SourceNames, SourceTrack,
    StoredSearchOutcome, StuckGrab, StudioMonitoring, TRACK_DELETED_REASON, TargetSearchOutcome,
    TrackFileRepo, TrackHistoryRepo, TrackRepo, TrackUpdate, TrackedMovie, UpsertChildrenCounts,
    UserDeletion, UserProfile, UserRecord, UserRepo, UserUpdate, UserUpdateOutcome, WatchAccount,
    WebhooksSettings, WebhooksSettingsRepo, WebhooksSettingsUpdate,
};
pub use storage::Storage;

#[cfg(feature = "auth")]
pub use auth::SqliteSessionStore;
#[cfg(feature = "auth")]
pub use repo::{CalendarToken, CalendarTokenRepo, CalendarTokenView};

#[cfg(feature = "crypto")]
pub use repo::{
    ClientVerdict, DownloadClientRecord, DownloadClientRepo, DownloadClientUpdate, FormLoginUpdate,
    IndexerRecord, IndexerRepo, IndexerUpdate, JellyfinSettings, JellyfinSettingsRepo,
    JellyfinSettingsUpdate, MetadataSettings, MetadataSettingsRepo, MetadataSettingsUpdate,
    NewDownloadClient, NewIndexer, NewSubscriber, PathMappingPair, PlexSettings, PlexSettingsRepo,
    PlexSettingsUpdate, SubscriberRecord, SubscriberRepo, SubscriberUpdate, UnreadRun,
};

pub use where_builder::{MovieFilter, SeriesFilter};
