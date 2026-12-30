//! Storage facade — the single public entry point to the persistence
//! layer.
//!
//! [`Storage`] wraps a [`Pool`], applying the PRAGMAs on open and
//! running the embedded migrations, then hands out repos bound to that
//! pool. Consumers depend on `Storage` and the repo types, never on the
//! pool directly.

use std::path::{Path, PathBuf};
use std::sync::Arc;

#[cfg(feature = "crypto")]
use cider_common::crypto::Encryptor;
use cider_common::path;

use crate::config::DB_FILE_NAME;
use crate::error::StorageError;
use crate::grab_gate::{GrabClaim, GrabClaims, GrabGate, GrabRegistration, SettledGrabs};
use crate::pool::{self, Pool};
#[cfg(feature = "auth")]
use crate::repo::CalendarTokenRepo;
use crate::repo::{
    ActivityEventRepo, ActivityRepo, AlbumRepo, ApiKeyRepo, ArtistRepo, BlocklistRepo,
    BrowseSettingsRepo, CleanupRunRepo, CleanupSettingsRepo, CutoffRepo, DownloadHoldRepo,
    DownloadSettingsRepo, EpisodeFileRepo, EpisodeHistoryRepo, EpisodeRepo, GrabHistoryRepo,
    GrabRefusalRepo, GrabTrackRepo, IndexerHealthSettingsRepo, IndexerSearchOutcomeRepo,
    LeftNameRepo, LibrarySettingsRepo, LibraryTitleRepo, MetadataProfileRepo, MovieFileRepo,
    MovieHistoryRepo, MovieRepo, PlexLookRepo, QualityProfileRepo, ReconcileSettingsRepo,
    RequestRepo, RootFolderRepo, ScanReviewItemRepo, ScanRunRepo, SeasonRepo, SeriesRepo,
    SessionRepo, SetupSettingsRepo, SitOutRepo, SoulseekExpectationRepo, SubtitleWorkRepo,
    TrackFileRepo, TrackHistoryRepo, TrackRepo, UserRepo, WebhooksSettingsRepo,
};
#[cfg(feature = "crypto")]
use crate::repo::{
    DownloadClientRepo, IndexerRepo, JellyfinSettingsRepo, MetadataSettingsRepo, PlexSettingsRepo,
    SlskdRepo, SubscriberRepo, SubtitleSettingsRepo, TrackerSessionRepo,
};

/// The persistence layer's public handle.
///
/// Cheap to clone: an `Arc` of the underlying sqlx pool, of the grab-registration
/// gate and grab claims, and — under the `crypto` feature — of the at-rest [`Encryptor`].
#[derive(Clone)]
pub struct Storage {
    pool: Pool,
    data_dir: PathBuf,
    grab_gate: Arc<GrabGate>,
    grab_claims: Arc<GrabClaims>,
    #[cfg(feature = "crypto")]
    encryptor: Arc<Encryptor>,
}

impl std::fmt::Debug for Storage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The `encryptor` field carries key material and has no `Debug`;
        // it is deliberately omitted, so this is non-exhaustive.
        f.debug_struct("Storage")
            .field("pool", &self.pool)
            .finish_non_exhaustive()
    }
}

impl Storage {
    /// Open (or create) the database at `path`, apply the project PRAGMAs
    /// and run every pending migration.
    ///
    /// # Errors
    /// Returns [`StorageError::PoolInit`] if the database cannot be opened
    /// or a PRAGMA is rejected, or [`StorageError::Migrate`] if a migration
    /// fails to apply.
    pub async fn open(path: &Path) -> Result<Self, StorageError> {
        let pool = Pool::open(path).await?;
        crate::migrate::run(&pool).await?;
        let data_dir = path::folder_of(path);
        Ok(Self::over(
            pool,
            data_dir,
            #[cfg(feature = "crypto")]
            Encryptor::load(data_dir)?,
        ))
    }

    /// Copy the database at `path` into the folder `into` and open the copy,
    /// migrated, under the instance key beside `path`.
    ///
    /// The original's folder stays as it is; another process may be writing it.
    ///
    /// # Errors
    /// [`StorageError::Crypto`] if no usable key lies beside `path`, another
    /// [`StorageError`] if the copy cannot be written, opened or migrated.
    pub async fn open_copy(path: &Path, into: &Path) -> Result<Self, StorageError> {
        #[cfg(feature = "crypto")]
        let encryptor = Encryptor::load_existing(path::folder_of(path))?;
        let copy = into.join(DB_FILE_NAME);
        pool::copy(path, &copy).await?;
        let pool = Pool::open(&copy).await?;
        crate::migrate::run(&pool).await?;
        Ok(Self::over(
            pool,
            into,
            #[cfg(feature = "crypto")]
            encryptor,
        ))
    }

    fn over(pool: Pool, data_dir: &Path, #[cfg(feature = "crypto")] encryptor: Encryptor) -> Self {
        Self {
            pool,
            data_dir: data_dir.to_owned(),
            grab_gate: Arc::default(),
            grab_claims: Arc::default(),
            #[cfg(feature = "crypto")]
            encryptor: Arc::new(encryptor),
        }
    }

    /// Bring everything committed so far onto the disk for good; without it a
    /// power cut may undo the last commits.
    ///
    /// # Errors
    /// [`StorageError::MakeDurable`] when the disk refuses; what was committed
    /// still stands.
    pub async fn make_commits_durable(&self) -> Result<(), StorageError> {
        self.pool.make_commits_durable().await
    }

    /// The directory holding the database file.
    #[must_use]
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    #[must_use]
    pub const fn users(&self) -> UserRepo<'_> {
        UserRepo::new(&self.pool)
    }

    #[must_use]
    pub const fn sessions(&self) -> SessionRepo<'_> {
        SessionRepo::new(&self.pool)
    }

    #[must_use]
    pub const fn api_keys(&self) -> ApiKeyRepo<'_> {
        ApiKeyRepo::new(&self.pool)
    }

    /// Watched-media cleanup policy (the singleton `cleanup_settings` row).
    /// Holds only policy, no secret.
    #[must_use]
    pub const fn cleanup_settings(&self) -> CleanupSettingsRepo<'_> {
        CleanupSettingsRepo::new(&self.pool)
    }

    /// Watched-media cleanup run-report log. Reports carry no secret.
    #[must_use]
    pub const fn cleanup_runs(&self) -> CleanupRunRepo<'_> {
        CleanupRunRepo::new(&self.pool)
    }

    /// Download-handling policy (the singleton `download_settings` row).
    /// Holds only policy, no secret.
    #[must_use]
    pub const fn download_settings(&self) -> DownloadSettingsRepo<'_> {
        DownloadSettingsRepo::new(&self.pool)
    }

    /// First-run onboarding completion (the singleton `setup_settings` row).
    /// Holds only the one-way completion latch, no secret.
    #[must_use]
    pub const fn setup_settings(&self) -> SetupSettingsRepo<'_> {
        SetupSettingsRepo::new(&self.pool)
    }

    /// First-run library-scan job status (the singleton `scan_run` row).
    #[must_use]
    pub const fn scan_run(&self) -> ScanRunRepo<'_> {
        ScanRunRepo::new(&self.pool)
    }

    /// First-run library-scan review queue (`scan_review_item`).
    #[must_use]
    pub const fn scan_review_items(&self) -> ScanReviewItemRepo<'_> {
        ScanReviewItemRepo::new(&self.pool)
    }

    /// Webhook event-bus + background-loop cadence settings (the singleton
    /// `webhooks_settings` row). Holds no secret.
    #[must_use]
    pub const fn webhooks_settings(&self) -> WebhooksSettingsRepo<'_> {
        WebhooksSettingsRepo::new(&self.pool)
    }

    /// Failed-download reconciliation policy (the singleton `reconcile_settings`
    /// row). Holds no secret.
    #[must_use]
    pub const fn reconcile_settings(&self) -> ReconcileSettingsRepo<'_> {
        ReconcileSettingsRepo::new(&self.pool)
    }

    /// Background indexer health-reprobe cadence (the singleton
    /// `indexer_health_settings` row). Holds no secret.
    #[must_use]
    pub const fn indexer_health_settings(&self) -> IndexerHealthSettingsRepo<'_> {
        IndexerHealthSettingsRepo::new(&self.pool)
    }

    /// Filesystem-browse allowed-roots settings (the singleton `browse_settings`
    /// row). Holds no secret.
    #[must_use]
    pub const fn browse_settings(&self) -> BrowseSettingsRepo<'_> {
        BrowseSettingsRepo::new(&self.pool)
    }

    /// The old names of albums' files that are still to go from the disk.
    #[must_use]
    pub const fn left_names(&self) -> LeftNameRepo<'_> {
        LeftNameRepo::new(&self.pool)
    }

    /// What cider may do with the library's files on disk (the singleton
    /// `library_settings` row). Holds no secret.
    #[must_use]
    pub const fn library_settings(&self) -> LibrarySettingsRepo<'_> {
        LibrarySettingsRepo::new(&self.pool)
    }

    /// What cider did to each album in Plex.
    #[must_use]
    pub const fn plex_looks(&self) -> PlexLookRepo<'_> {
        PlexLookRepo::new(&self.pool)
    }

    /// What cider found of, and still makes for, the subtitles of each video.
    #[must_use]
    pub const fn subtitle_work(&self) -> SubtitleWorkRepo<'_> {
        SubtitleWorkRepo::new(&self.pool)
    }

    /// Grab-history repository. Holds no secrets, so it needs no encryptor.
    #[must_use]
    pub const fn grab_history(&self) -> GrabHistoryRepo<'_> {
        GrabHistoryRepo::new(&self.pool)
    }

    /// The movies, series, artists and albums of the library, read alike.
    #[must_use]
    pub const fn library_titles(&self) -> LibraryTitleRepo<'_> {
        LibraryTitleRepo::new(&self.pool)
    }

    /// Each indexer's search outcomes (`indexer_search_outcome`).
    #[must_use]
    pub const fn indexer_search_outcomes(&self) -> IndexerSearchOutcomeRepo<'_> {
        IndexerSearchOutcomeRepo::new(&self.pool)
    }

    /// Each indexer's run of failures: the writes that start, grow and end it.
    #[must_use]
    pub const fn sit_outs(&self) -> SitOutRepo<'_> {
        SitOutRepo::new(&self.pool)
    }

    /// Download-hold repository — completed downloads an import loop keeps on
    /// their client for a while instead of removing them. Holds no secret.
    #[must_use]
    pub const fn download_holds(&self) -> DownloadHoldRepo<'_> {
        DownloadHoldRepo::new(&self.pool)
    }

    /// Register a grab from its client push until its `grab_history` row is
    /// written, so no import loop's queue snapshot can claim its download
    /// untargeted. Never waits. Holds only across clones of this handle.
    pub fn grab_registration(&self) -> GrabRegistration<'_> {
        self.grab_gate.register()
    }

    /// Claim `items` of one `kind` for an automatic grab: `None` while another
    /// grab, or a request being taken back, holds any of them. Never waits. Holds
    /// only across clones of this handle.
    pub fn claim_grab(&self, kind: &'static str, items: &[i64]) -> Option<GrabClaim<'_>> {
        self.grab_claims.claim(kind, items)
    }

    /// Claim `items` of one `kind` for a caller that must find no grab of them
    /// under way: waits, without a limit of its own, while a grab holds any of
    /// them or any grab is registering. Until the claim drops, no automatic grab
    /// starts for them. Holds only across clones of this handle.
    pub async fn claim_when_no_grab_runs(
        &self,
        kind: &'static str,
        items: &[i64],
    ) -> GrabClaim<'_> {
        let claim = self.grab_claims.claim_when_free(kind, items).await;
        self.grab_gate.until_settled().await;
        claim
    }

    /// For an import loop about to read a download client's queue: `None` while a
    /// grab is registering, otherwise a ticket that must confirm the read before
    /// it is used. Import loops never exclude each other.
    #[must_use]
    pub fn try_settled_grabs(&self) -> Option<SettledGrabs<'_>> {
        self.grab_gate.settled()
    }

    /// Download-blocklist repository — releases the reconciler must not grab
    /// again. Holds no secret.
    #[must_use]
    pub const fn blocklist(&self) -> BlocklistRepo<'_> {
        BlocklistRepo::new(&self.pool)
    }

    /// Grab-refusal repository — each refusal of one copy at its grab, the
    /// second of which blocklists the copy for a while.
    #[must_use]
    pub const fn grab_refusals(&self) -> GrabRefusalRepo<'_> {
        GrabRefusalRepo::new(&self.pool)
    }

    /// Item-coverage repository — the tracks each item grab covers.
    #[must_use]
    pub const fn grab_tracks(&self) -> GrabTrackRepo<'_> {
        GrabTrackRepo::new(&self.pool)
    }

    /// Match-time Soulseek audio-file-count expectations — the
    /// server-owned record the grab count gate reads instead of a client-echoed
    /// wire value. Holds no secret.
    #[must_use]
    pub const fn soulseek_expectations(&self) -> SoulseekExpectationRepo<'_> {
        SoulseekExpectationRepo::new(&self.pool)
    }

    /// The activity timeline - the read-only, paged UNION over grabs, the
    /// movie / episode / track history tables and automatic unmonitors. Holds
    /// no secret.
    #[must_use]
    pub const fn activity(&self) -> ActivityRepo<'_> {
        ActivityRepo::new(&self.pool)
    }

    /// Indexer configuration repository. Its `_enc` columns are encrypted
    /// at rest via the facade's [`Encryptor`].
    #[cfg(feature = "crypto")]
    #[must_use]
    pub fn indexers(&self) -> IndexerRepo<'_> {
        IndexerRepo::new(&self.pool, &self.encryptor)
    }

    /// Download-client configuration repository. Its `password_enc` column
    /// is encrypted at rest via the facade's [`Encryptor`].
    #[cfg(feature = "crypto")]
    #[must_use]
    pub fn download_clients(&self) -> DownloadClientRepo<'_> {
        DownloadClientRepo::new(&self.pool, &self.encryptor)
    }

    /// The writes that add an slskd as a source and a download client at once,
    /// and the read that pairs them.
    #[cfg(feature = "crypto")]
    #[must_use]
    pub fn slskd(&self) -> SlskdRepo<'_> {
        SlskdRepo::new(&self.pool, &self.encryptor)
    }

    /// Persisted tracker-session repository. Its `session_enc`
    /// column is encrypted at rest via the facade's [`Encryptor`].
    #[cfg(feature = "crypto")]
    #[must_use]
    pub fn tracker_sessions(&self) -> TrackerSessionRepo<'_> {
        TrackerSessionRepo::new(&self.pool, &self.encryptor)
    }

    /// Webhook-subscriber repository. Its `bearer_enc` column is
    /// encrypted at rest via the facade's [`Encryptor`].
    #[cfg(feature = "crypto")]
    #[must_use]
    pub fn subscribers(&self) -> SubscriberRepo<'_> {
        SubscriberRepo::new(&self.pool, &self.encryptor)
    }

    /// Metadata-provider settings (the singleton `metadata_settings` row). Its
    /// `tmdb_api_key_enc` column is encrypted at rest via the facade's
    /// [`Encryptor`].
    #[cfg(feature = "crypto")]
    #[must_use]
    pub fn metadata_settings(&self) -> MetadataSettingsRepo<'_> {
        MetadataSettingsRepo::new(&self.pool, &self.encryptor)
    }

    /// Plex library-refresh settings (the singleton `plex_settings` row). Its
    /// `token_enc` column is encrypted at rest via the
    /// facade's [`Encryptor`].
    #[cfg(feature = "crypto")]
    #[must_use]
    pub fn plex_settings(&self) -> PlexSettingsRepo<'_> {
        PlexSettingsRepo::new(&self.pool, &self.encryptor)
    }

    /// The singleton Jellyfin settings row. Its API key is never stored in
    /// plaintext.
    #[cfg(feature = "crypto")]
    #[must_use]
    pub fn jellyfin_settings(&self) -> JellyfinSettingsRepo<'_> {
        JellyfinSettingsRepo::new(&self.pool, &self.encryptor)
    }

    /// The singleton subtitle settings row. Its API key is never stored in
    /// plaintext.
    #[cfg(feature = "crypto")]
    #[must_use]
    pub fn subtitle_settings(&self) -> SubtitleSettingsRepo<'_> {
        SubtitleSettingsRepo::new(&self.pool, &self.encryptor)
    }

    /// Root-folder repository. Holds no secret.
    #[must_use]
    pub const fn root_folders(&self) -> RootFolderRepo<'_> {
        RootFolderRepo::new(&self.pool)
    }

    /// Quality-profile repository. Holds no secret.
    #[must_use]
    pub const fn quality_profiles(&self) -> QualityProfileRepo<'_> {
        QualityProfileRepo::new(&self.pool)
    }

    /// Activity-event repository: what cider changed on its own, per
    /// movie, episode, season or album. Holds no secret.
    #[must_use]
    pub const fn activity_events(&self) -> ActivityEventRepo<'_> {
        ActivityEventRepo::new(&self.pool)
    }

    /// Movie-library repository. Holds no secret.
    #[must_use]
    pub const fn movies(&self) -> MovieRepo<'_> {
        MovieRepo::new(&self.pool)
    }

    /// Movie-file repository. Holds no secret.
    #[must_use]
    pub const fn movie_files(&self) -> MovieFileRepo<'_> {
        MovieFileRepo::new(&self.pool)
    }

    /// Movie-history repository. Holds no secret.
    #[must_use]
    pub const fn movie_history(&self) -> MovieHistoryRepo<'_> {
        MovieHistoryRepo::new(&self.pool)
    }

    /// Series-library repository. Holds no secret.
    #[must_use]
    pub const fn series(&self) -> SeriesRepo<'_> {
        SeriesRepo::new(&self.pool)
    }

    /// Season repository. Holds no secret.
    #[must_use]
    pub const fn seasons(&self) -> SeasonRepo<'_> {
        SeasonRepo::new(&self.pool)
    }

    /// Episode repository. Holds no secret.
    #[must_use]
    pub const fn episodes(&self) -> EpisodeRepo<'_> {
        EpisodeRepo::new(&self.pool)
    }

    /// Episode-file repository. Holds no secret.
    #[must_use]
    pub const fn episode_files(&self) -> EpisodeFileRepo<'_> {
        EpisodeFileRepo::new(&self.pool)
    }

    /// Episode-history repository. Holds no secret.
    #[must_use]
    pub const fn episode_history(&self) -> EpisodeHistoryRepo<'_> {
        EpisodeHistoryRepo::new(&self.pool)
    }

    /// Calendar-feed token repository. Stores only token hashes + lookup
    /// prefixes, never the plaintext; the HMAC compare on verification takes the
    /// caller's signing key.
    #[cfg(feature = "auth")]
    #[must_use]
    pub const fn calendar_tokens(&self) -> CalendarTokenRepo<'_> {
        CalendarTokenRepo::new(&self.pool)
    }

    /// Metadata-profile repository. Holds no secret.
    #[must_use]
    pub const fn metadata_profiles(&self) -> MetadataProfileRepo<'_> {
        MetadataProfileRepo::new(&self.pool)
    }

    /// Artist-library repository. Holds no secret.
    #[must_use]
    pub const fn artists(&self) -> ArtistRepo<'_> {
        ArtistRepo::new(&self.pool)
    }

    /// Album repository. Holds no secret.
    #[must_use]
    pub const fn albums(&self) -> AlbumRepo<'_> {
        AlbumRepo::new(&self.pool)
    }

    /// Track repository. Holds no secret.
    #[must_use]
    pub const fn tracks(&self) -> TrackRepo<'_> {
        TrackRepo::new(&self.pool)
    }

    /// Track-file repository. Holds no secret.
    #[must_use]
    pub const fn track_files(&self) -> TrackFileRepo<'_> {
        TrackFileRepo::new(&self.pool)
    }

    /// Which monitored movies, episodes, seasons and albums are at their
    /// quality profile's cutoff. Holds no secret.
    #[must_use]
    pub const fn cutoff(&self) -> CutoffRepo<'_> {
        CutoffRepo::new(&self.pool)
    }

    /// Track-history repository. Holds no secret.
    #[must_use]
    pub const fn track_history(&self) -> TrackHistoryRepo<'_> {
        TrackHistoryRepo::new(&self.pool)
    }

    /// Request repository. Holds no secret.
    #[must_use]
    pub const fn requests(&self) -> RequestRepo<'_> {
        RequestRepo::new(&self.pool)
    }

    /// Liveness probe for `/ready`.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] when the probe round-trip fails.
    pub async fn ping(&self) -> Result<(), StorageError> {
        self.pool.ping().await
    }

    /// Borrow the underlying pool. Retained so the composition root can
    /// hand the pool to the HTTP layer (which uses it as Axum state) while
    /// still routing all persistence through `Storage`.
    #[must_use]
    pub const fn pool(&self) -> &Pool {
        &self.pool
    }

    /// Close the underlying pool.
    pub async fn close(&self) {
        self.pool.close().await;
    }
}

#[cfg(test)]
mod test;
