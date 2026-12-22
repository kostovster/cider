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
    LibraryTitleRepo, MetadataProfileRepo, MovieFileRepo, MovieHistoryRepo, MovieRepo,
    QualityProfileRepo, ReconcileSettingsRepo, RequestRepo, RootFolderRepo, ScanReviewItemRepo,
    ScanRunRepo, SeasonRepo, SeriesRepo, SessionRepo, SetupSettingsRepo, SitOutRepo,
    SoulseekExpectationRepo, TrackFileRepo, TrackHistoryRepo, TrackRepo, UserRepo,
    WebhooksSettingsRepo,
};
#[cfg(feature = "crypto")]
use crate::repo::{
    DownloadClientRepo, IndexerRepo, JellyfinSettingsRepo, MetadataSettingsRepo, PlexSettingsRepo,
    SlskdRepo, SubscriberRepo, TrackerSessionRepo,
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
        let data_dir = folder_of(path);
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
        let encryptor = Encryptor::load_existing(folder_of(path))?;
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

fn folder_of(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::collections::BTreeMap;
    use std::ffi::OsString;
    use std::path::Path;
    use std::time::Duration;

    #[cfg(feature = "crypto")]
    use cider_common::crypto::CryptoError;
    use cider_core::Role;
    use tempfile::TempDir;

    #[cfg(feature = "crypto")]
    use crate::error::StorageError;
    #[cfg(feature = "crypto")]
    use crate::repo::MetadataSettingsUpdate;
    use crate::repo::NewSession;
    use crate::test_util::{self, TestStorage, storage};

    use super::Storage;

    #[tokio::test]
    async fn two_queue_snapshots_taken_together_both_proceed() {
        let TestStorage { storage, dir: _dir } = storage().await;

        let first = storage.try_settled_grabs();
        let second = storage.try_settled_grabs();

        assert_eq!(
            (true, true),
            (first.is_some(), second.is_some()),
            "with no grab registering, one import loop's snapshot never defers another's",
        );
    }

    #[tokio::test]
    async fn an_item_one_grab_claims_is_refused_to_another_until_it_ends() {
        let TestStorage { storage, dir: _dir } = storage().await;

        let first = storage.claim_grab("tv", &[1, 2]);
        let overlapping = storage.claim_grab("tv", &[2, 3]).is_some();
        let disjoint = storage.claim_grab("tv", &[3]).is_some();
        let other_kind = storage.claim_grab("movie", &[1]).is_some();
        drop(first);
        let after = storage.claim_grab("tv", &[2, 3]).is_some();

        assert_eq!(
            (false, true, true, true),
            (overlapping, disjoint, other_kind, after),
            "a claim refuses only the same kind's items another claim holds, until it drops",
        );
    }

    #[tokio::test]
    async fn a_claim_waits_for_a_grab_of_its_items_and_for_every_push_to_be_recorded() {
        let TestStorage { storage, dir: _dir } = storage().await;
        tokio::time::pause();
        let grabbing = storage.claim_grab("tv", &[1, 2]);
        let registering = storage.grab_registration();
        let mut waiting = std::pin::pin!(storage.claim_when_no_grab_runs("tv", &[2, 3]));
        let mut still = async || {
            tokio::time::timeout(Duration::from_secs(1), waiting.as_mut())
                .await
                .is_err()
        };

        let while_grabbing = still().await;
        drop(grabbing);
        let while_registering = still().await;
        drop(registering);
        let claim = waiting.await;
        let refused = storage.claim_grab("tv", &[3]).is_none();
        drop(claim);

        assert_eq!(
            (true, true, true, true),
            (
                while_grabbing,
                while_registering,
                refused,
                storage.claim_grab("tv", &[3]).is_some(),
            ),
        );
    }

    #[tokio::test]
    async fn a_queue_snapshot_defers_while_a_grab_is_registering() {
        let TestStorage { storage, dir: _dir } = storage().await;

        let registering = storage.grab_registration();
        let during = storage.try_settled_grabs().is_some();
        drop(registering);
        let after = storage.try_settled_grabs().is_some();

        assert_eq!(
            (false, true),
            (during, after),
            "a snapshot defers only while a grab is between its push and its row",
        );
    }

    #[tokio::test]
    async fn a_grab_registering_during_a_queue_read_voids_that_read() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let snapshot = storage.try_settled_grabs().expect("no grab is registering");

        let registering = storage.grab_registration();
        drop(registering);

        assert_eq!(
            None,
            snapshot.confirm(()),
            "a grab that registers while the queue is read voids that read",
        );
    }

    #[tokio::test]
    async fn a_registration_that_ended_before_the_snapshot_leaves_it_valid() {
        let TestStorage { storage, dir: _dir } = storage().await;
        drop(storage.grab_registration());

        let snapshot = storage.try_settled_grabs().expect("no grab is registering");

        assert_eq!(
            Some(()),
            snapshot.confirm(()),
            "a grab whose row was written before the read began does not void it",
        );
    }

    #[tokio::test]
    async fn open_runs_migrations_and_pings() {
        let dir = TempDir::new().expect("tempdir");
        let storage = Storage::open(&dir.path().join("cider.db"))
            .await
            .expect("open");
        storage.ping().await.expect("ping");
        // Tables exist if a create succeeds.
        storage
            .users()
            .create("probe", "h", Role::User, 1)
            .await
            .expect("create after migrate");
        storage.close().await;
    }

    #[tokio::test]
    async fn a_copy_holds_what_was_committed_while_a_writer_holds_its_lock() {
        let TestStorage { storage, dir } = storage().await;
        storage
            .users()
            .create("kept", "h", Role::User, 1)
            .await
            .expect("create");
        let mut writing = storage.pool().begin_immediate().await.expect("the lock");
        sqlx::query("DELETE FROM users")
            .execute(&mut *writing)
            .await
            .expect("a write not yet committed");
        let folder = TempDir::new().expect("tempdir");

        let copy = Storage::open_copy(&dir.path().join("cider.db"), folder.path())
            .await
            .expect("the copy opens beside the writer");
        let copied = usernames(&copy).await;
        copy.users()
            .create("in the copy", "h", Role::User, 2)
            .await
            .expect("the copy is a database of its own");
        copy.close().await;
        writing.rollback().await.expect("release the lock");

        assert_eq!(
            (vec!["kept".to_owned()], vec!["kept".to_owned()]),
            (copied, usernames(&storage).await),
            "the copy holds the committed row, and a write to it reaches the original's rows \
             in no way",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_copy_of_a_symlinked_database_in_use_holds_what_was_committed() {
        let dir = TempDir::new().expect("tempdir");
        let (real, data) = (dir.path().join("real"), dir.path().join("data"));
        for folder in [&real, &data] {
            std::fs::create_dir(folder).expect("mkdir");
        }
        let path = data.join("cider.db");
        test_util::seed_at(&real.join("cider.db"));
        std::os::unix::fs::symlink(real.join("cider.db"), &path).expect("the link");
        let storage = Storage::open(&path).await.expect("open through the link");
        storage
            .users()
            .create("kept", "h", Role::User, 1)
            .await
            .expect("create");
        let folder = TempDir::new().expect("tempdir");

        let copy = Storage::open_copy(&path, folder.path())
            .await
            .expect("the copy opens, its key read beside the link");
        let copied = usernames(&copy).await;
        copy.close().await;
        storage.close().await;

        assert_eq!(
            vec!["kept".to_owned()],
            copied,
            "the copy holds the row the running database keeps in the WAL beside its own file",
        );
    }

    #[tokio::test]
    async fn a_copy_runs_the_pending_migrations_and_leaves_the_original_s_folder_as_it_was() {
        let TestStorage { storage, dir } = storage().await;
        let shipped = migrations_applied(&storage).await;
        for statement in [
            "DROP INDEX idx_grab_history_picked_episode",
            "ALTER TABLE grab_history DROP COLUMN picked_episode_id",
            "ALTER TABLE grab_history DROP COLUMN picked_by_hand",
            "DELETE FROM _sqlx_migrations WHERE version = 132",
            "ALTER TABLE cleanup_settings DROP COLUMN watch_quorum_rule",
            "DELETE FROM _sqlx_migrations WHERE version = 131",
            "DELETE FROM _sqlx_migrations WHERE version = 130",
            "DROP TABLE soulseek_match_folders",
            "DELETE FROM _sqlx_migrations WHERE version = 129",
            "ALTER TABLE albums DROP COLUMN left_out_of_discography",
            "DELETE FROM _sqlx_migrations WHERE version = 128",
        ] {
            sqlx::query(statement)
                .execute(storage.pool().write())
                .await
                .expect("take five migrations back");
        }
        assert_eq!(
            shipped - 5,
            migrations_applied(&storage).await,
            "five are pending",
        );
        storage.close().await;
        let before = files_in(dir.path());
        let folder = TempDir::new().expect("tempdir");

        let copy = Storage::open_copy(&dir.path().join("cider.db"), folder.path())
            .await
            .expect("the copy opens");
        let applied = migrations_applied(&copy).await;
        copy.close().await;

        assert_eq!(shipped, applied, "the copy is migrated");
        assert!(
            before == files_in(dir.path()),
            "no file beside the original is changed, added or gone: {:?}",
            files_in(dir.path()).keys(),
        );
    }

    #[cfg(feature = "crypto")]
    #[tokio::test]
    async fn a_copy_reads_its_secrets_with_the_original_s_key_and_never_creates_one() {
        let TestStorage { storage, dir } = storage().await;
        let settings = MetadataSettingsUpdate {
            tmdb_api_key: Some("a-tmdb-key".to_owned()),
            tmdb_region: "US".to_owned(),
            musicbrainz_user_agent: None,
        };
        storage
            .metadata_settings()
            .put(&settings, 1)
            .await
            .expect("store a secret");
        storage.close().await;
        let path = dir.path().join("cider.db");
        let folder = TempDir::new().expect("tempdir");

        let copy = Storage::open_copy(&path, folder.path())
            .await
            .expect("the copy opens");
        let read = copy
            .metadata_settings()
            .get()
            .await
            .map(|row| row.to_update());
        copy.close().await;
        let key = dir.path().join("instance_key");
        std::fs::remove_file(&key).expect("the key goes");
        let another = TempDir::new().expect("tempdir");
        let keyless = Storage::open_copy(&path, another.path()).await;

        assert_eq!(
            settings,
            read.expect("the copy's secret decrypts"),
            "the key beside the original opens the copy's secret",
        );
        assert!(
            matches!(&keyless, Err(StorageError::Crypto { source: CryptoError::KeyIo { path, .. } })
                if *path == key.display().to_string()),
            "a database with no key beside it is refused, naming the key's path",
        );
        assert_eq!(
            (false, BTreeMap::new()),
            (key.exists(), files_in(another.path())),
            "no key is created, and no copy is made that nothing could read",
        );
    }

    async fn usernames(storage: &Storage) -> Vec<String> {
        storage
            .users()
            .list()
            .await
            .expect("users")
            .into_iter()
            .map(|user| user.username)
            .collect()
    }

    async fn migrations_applied(storage: &Storage) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM _sqlx_migrations")
            .fetch_one(storage.pool().read())
            .await
            .expect("the applied migrations")
    }

    fn files_in(folder: &Path) -> BTreeMap<OsString, Vec<u8>> {
        std::fs::read_dir(folder)
            .expect("the folder")
            .map(|entry| {
                let entry = entry.expect("an entry");
                let bytes = std::fs::read(entry.path()).expect("the file");
                (entry.file_name(), bytes)
            })
            .collect()
    }

    #[tokio::test]
    async fn deleting_a_user_cascades_to_sessions_and_api_keys() {
        let TestStorage { storage, dir: _dir } = storage().await;

        let user = storage
            .users()
            .create("cascade", "h", Role::Admin, 1)
            .await
            .expect("create user");
        storage
            .sessions()
            .create(&NewSession {
                id: "s-cascade".to_owned(),
                user_id: user.id,
                created_at: 1,
                last_seen_at: 1,
                expires_at: 9_999,
                csrf_token: "csrf".to_owned(),
                user_agent: None,
                ip: None,
            })
            .await
            .expect("create session");
        let key = storage
            .api_keys()
            .create(user.id, "k", "h", "cdr_x", 1)
            .await
            .expect("create api key");

        storage.users().delete(user.id).await.expect("delete user");

        // foreign_keys=ON must have cascaded the child rows away.
        assert_eq!(
            None,
            storage
                .sessions()
                .by_id("s-cascade")
                .await
                .expect("session lookup"),
            "session must cascade-delete with its user",
        );
        assert_eq!(
            None,
            storage.api_keys().by_id(key.id).await.expect("key lookup"),
            "api key must cascade-delete with its user",
        );
        storage.close().await;
    }
}
