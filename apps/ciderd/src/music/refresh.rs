// The add-artist path persists the artist + one album row per release group but deliberately populates NO tracks (a per-album `album_tracks` fan-out at add time would issue dozens-to-hundreds of rate-limited MusicBrainz requests and stall the add).

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::Arc;

use jiff::Timestamp;

use cider_core::{Album, AlbumEdition, Artist, MbId, MediaType, Track, TrackMetadata};
use cider_events::{LibraryChange, LibraryChangeAction, LibraryPublisher};
use cider_metadata::MetadataError;
use cider_metadata::MusicMetadataProviderCore;
use cider_metadata::wikimedia::ArtistEnrichmentSource;
use cider_storage::repo::ArtistEnrichment as StoredEnrichment;
use cider_storage::{RecordingFile, Storage, StorageError, WebhooksSettings};

use super::{MusicCollaborators, to_storage_enrichment};

pub use self::adoption::{ListedTracks, Tracklist, edition_takes_every_file, ensure_album_tracks};
use self::edition::Judgement;
use self::refill::{FillPlan, HomeFolder};

mod adoption;
mod discography;
mod edition;
mod lengths;
mod merge;
mod refill;

// Small enough that a systematic failure surfaces within a minute of MusicBrainz-paced work, large enough not to flood the logs.
const ENRICH_LOG_EVERY: usize = 25;

/// What one track-refresh tick observed, logged at tick end for visibility.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct TickMetrics {
    /// Track-refresh candidates examined this tick.
    considered: usize,
    /// Albums that gained tracks this tick.
    populated: usize,
    /// Track rows created across all populated albums.
    tracks_created: usize,
    /// Surplus files moved onto a track created this tick.
    relinked: usize,
    /// Albums left untouched (and stamped) because their tracks and the
    /// provider's tracklist are not the same release.
    mismatched: usize,
    /// Albums stamped because the provider does not know their release group, or
    /// the release a library scan filled them from.
    not_found: usize,
    /// Albums left unstamped because the provider listed no tracks for them yet.
    awaiting_tracklist: usize,
    /// Albums compared with their standard edition.
    judged: usize,
    /// Tracks made optional because they are not on their album's standard
    /// edition.
    made_optional: usize,
    /// Per-album provider / persist failures (counted, never aborting the tick).
    errored: usize,
    /// Enrichment candidates that resolved to at least one image/bio datum.
    enriched: usize,
    /// Enrichment candidates that resolved to a genuine absence (stamped, so not
    /// retried).
    absent: usize,
    /// Enrichment candidates hit by a transport error (left unstamped to retry).
    enrich_errored: usize,
    // Artists whose release groups were read again.
    discographies_checked: usize,
    albums_added: usize,
    // Albums a re-check marked as listed or left out anew.
    albums_noted: u64,
    // Discography re-checks a provider or storage failure left for a later
    // tick.
    recheck_errored: usize,
}

impl TickMetrics {
    fn merge(&mut self, other: Self) {
        self.considered += other.considered;
        self.populated += other.populated;
        self.tracks_created += other.tracks_created;
        self.relinked += other.relinked;
        self.mismatched += other.mismatched;
        self.not_found += other.not_found;
        self.awaiting_tracklist += other.awaiting_tracklist;
        self.judged += other.judged;
        self.made_optional += other.made_optional;
        self.errored += other.errored;
        self.enriched += other.enriched;
        self.absent += other.absent;
        self.enrich_errored += other.enrich_errored;
        self.discographies_checked += other.discographies_checked;
        self.albums_added += other.albums_added;
        self.albums_noted += other.albums_noted;
        self.recheck_errored += other.recheck_errored;
    }

    const fn changed_an_album(&self) -> bool {
        0 < self.tracks_created + self.relinked + self.made_optional
    }

    fn failure() -> Self {
        Self {
            errored: 1,
            ..Self::default()
        }
    }

    fn recheck_failure() -> Self {
        Self {
            recheck_errored: 1,
            ..Self::default()
        }
    }
}

fn tell(library: &dyn LibraryPublisher, artist_id: i64) {
    library.publish_library(LibraryChange::new(
        MediaType::Music,
        LibraryChangeAction::Changed,
        artist_id,
    ));
}

struct RefreshRun<'run> {
    storage: &'run Storage,
    provider: &'run dyn MusicMetadataProviderCore,
    music_roots: Vec<PathBuf>,
    // The `tracks_refreshed_at` stamp the run writes.
    now: Timestamp,
}

/// Run the music track-refresh loop forever. Each cycle re-reads its cadence from
/// the `webhooks_settings` row (`rss_sync_secs`), so a change
/// applies without a restart; spawned only when a music-metadata provider is
/// configured.
pub async fn run_track_refresh_loop(
    collaborators: Arc<MusicCollaborators>,
    library: Arc<dyn LibraryPublisher>,
) {
    let (collaborators, library) = (&collaborators, library.as_ref());
    crate::reload::every(
        || crate::reload::webhooks(collaborators.storage()),
        |settings: &WebhooksSettings| settings.rss_sync_secs.duration(),
        lengths::UnknownLengths::default(),
        move |_settings: WebhooksSettings, mut unknown_lengths: lengths::UnknownLengths| async move {
            let now = Timestamp::now();
            // Load the metadata provider once per cycle and reuse it across this
            // tick's serial provider calls; a credential reload is picked up on the
            // next cycle.
            let metadata = collaborators.metadata();
            // `refresh_once` logs its own per-tick metrics; the returned value is
            // only read by the in-crate tests.
            let _metrics = refresh_once(collaborators.storage(), &*metadata, library, now).await;
            unknown_lengths
                .fill_missing(collaborators.storage(), &*metadata)
                .await;
            merge::merge_monitored(
                collaborators.storage(),
                &collaborators.adoptions(),
                collaborators.notifiers(),
                library,
                now,
            )
            .await;
            // The fill-if-null enrichment pass runs only when an enrichment source is
            // wired; it walks the never-checked artists and back-fills their
            // image/bio serially (its own logged metrics).
            if let Some(enrichment) = collaborators.enrichment() {
                let _ = enrich_once(
                    collaborators.storage(),
                    &*metadata,
                    enrichment,
                    library,
                    now,
                )
                .await;
            }
            unknown_lengths
        },
    )
    .await;
}

/// One track-refresh tick over `provider`, returning the per-tick metrics (also
/// logged): it adds the new albums of the artists due their weekly
/// discography check, then refreshes the track-refresh candidates of every
/// monitored artist, stamping each album it finishes with `now`. It never
/// writes an artist's `last_search_at`.
pub(super) async fn refresh_once(
    storage: &Storage,
    provider: &dyn MusicMetadataProviderCore,
    library: &dyn LibraryPublisher,
    now: Timestamp,
) -> TickMetrics {
    let artists = match storage.artists().list_monitored().await {
        Ok(artists) => artists,
        Err(err) => {
            tracing::warn!(error = %err, "music track refresh could not list monitored artists");
            return TickMetrics::default();
        }
    };
    // Without the roots no home folder can be found, and an album refreshed blind
    // would be stamped without the files that could complete it.
    let music_roots = match storage.root_folders().paths_for(MediaType::Music).await {
        Ok(roots) => roots,
        Err(err) => {
            tracing::warn!(error = %err, "music track refresh could not list root folders");
            return TickMetrics::default();
        }
    };
    let run = RefreshRun {
        storage,
        provider,
        music_roots,
        now,
    };

    let mut metrics = discography::recheck_due(storage, provider, library, now).await;
    for artist in &artists {
        let refreshed = run.refresh_artist(artist.id).await;
        if refreshed.changed_an_album() {
            tell(library, artist.id);
        }
        metrics.merge(refreshed);
    }

    tracing::info!(
        considered = metrics.considered,
        populated = metrics.populated,
        tracks_created = metrics.tracks_created,
        relinked = metrics.relinked,
        mismatched = metrics.mismatched,
        not_found = metrics.not_found,
        awaiting_tracklist = metrics.awaiting_tracklist,
        judged = metrics.judged,
        made_optional = metrics.made_optional,
        errored = metrics.errored,
        discographies_checked = metrics.discographies_checked,
        albums_added = metrics.albums_added,
        albums_noted = metrics.albums_noted,
        recheck_errored = metrics.recheck_errored,
        artists = artists.len(),
        "music track refresh tick complete",
    );
    metrics
}

/// Fill the tracklists of artist `artist_id`'s albums the track refresh has not
/// finished, stamping each album it finishes with `now`.
///
/// # Errors
/// [`StorageError`] when the root folders cannot be listed.
pub async fn refresh_artist_tracks(
    storage: &Storage,
    provider: &dyn MusicMetadataProviderCore,
    artist_id: i64,
    now: Timestamp,
) -> Result<(), StorageError> {
    let run = RefreshRun {
        storage,
        provider,
        music_roots: storage.root_folders().paths_for(MediaType::Music).await?,
        now,
    };
    let metrics = run.refresh_artist(artist_id).await;
    tracing::info!(
        artist_id,
        populated = metrics.populated,
        tracks_created = metrics.tracks_created,
        errored = metrics.errored,
        "music track refresh of a new artist complete",
    );
    Ok(())
}

impl RefreshRun<'_> {
    // Each album's `album_tracks` call is awaited before the next, so the rate budget holds across the artist's whole discography.
    async fn refresh_artist(&self, artist_id: i64) -> TickMetrics {
        let albums = match self
            .storage
            .albums()
            .track_refresh_candidates(artist_id)
            .await
        {
            Ok(albums) => albums,
            Err(err) => {
                tracing::warn!(artist_id, error = %err, "music track refresh could not list refresh candidates");
                return TickMetrics::failure();
            }
        };

        let mut metrics = TickMetrics::default();
        for album in &albums {
            let Some(release_group) = album.mb_id.as_ref() else {
                continue;
            };
            metrics.considered += 1;
            metrics.merge(self.refresh_album(album, release_group).await);
        }
        metrics.merge(self.judge_artist(artist_id).await);
        metrics
    }

    async fn judge_artist(&self, artist_id: i64) -> TickMetrics {
        let albums = match self
            .storage
            .albums()
            .edition_judge_candidates(artist_id)
            .await
        {
            Ok(albums) => albums,
            Err(err) => {
                tracing::warn!(artist_id, error = %err, "music track refresh could not list the albums to compare with their standard edition");
                return TickMetrics::failure();
            }
        };
        let mut metrics = TickMetrics::default();
        for album in &albums {
            let Some(release_group) = album.mb_id.as_ref() else {
                continue;
            };
            metrics.merge(self.judge_album(album, release_group).await);
        }
        metrics
    }

    // A release group the provider no longer knows leaves nothing to compare with, so the album is stamped compared.
    async fn judge_album(&self, album: &Album, release_group: &MbId) -> TickMetrics {
        match self.provider.album_tracks(release_group).await {
            Ok(listed) if listed.is_empty() => awaiting_tracklist(album, release_group),
            Ok(listed) => match self.storage.tracks().by_album(album.id).await {
                Ok(stored) => self.judge(album, &stored, &listed).await,
                Err(err) => {
                    tracing::warn!(album_id = album.id, error = %err, "music track refresh could not read existing tracks");
                    TickMetrics::failure()
                }
            },
            Err(MetadataError::NotFound) => self.mark_extras(album, &[]).await,
            Err(err) => fetch_failed(album, release_group, &err),
        }
    }

    // A stored tracklist that shares no track with `listed` is another release, not a larger edition of it, so it is only stamped.
    async fn judge(
        &self,
        album: &Album,
        stored: &[Track],
        listed: &[TrackMetadata],
    ) -> TickMetrics {
        match edition::judge(stored, listed) {
            Judgement::Extras(extras) => self.mark_extras(album, &extras).await,
            Judgement::Disjoint => {
                tracing::info!(
                    album_id = album.id,
                    stored = stored.len(),
                    listed = listed.len(),
                    "music track refresh made no track optional: the album shares no track with its standard edition",
                );
                self.mark_extras(album, &[]).await
            }
        }
    }

    async fn mark_extras(&self, album: &Album, extras: &[&Track]) -> TickMetrics {
        match self.try_mark_extras(album, extras).await {
            Ok(metrics) => metrics,
            Err(err) => {
                tracing::warn!(album_id = album.id, error = %err, "music track refresh could not mark the tracks that are not on the standard edition");
                TickMetrics::failure()
            }
        }
    }

    async fn try_mark_extras(
        &self,
        album: &Album,
        extras: &[&Track],
    ) -> Result<TickMetrics, StorageError> {
        let ids: Vec<i64> = extras.iter().map(|track| track.id).collect();
        self.storage
            .tracks()
            .mark_edition_extras(album.id, &ids, self.now)
            .await
            .map(|marked| {
                if !marked.is_empty() {
                    let tracks = extras
                        .iter()
                        .filter(|track| marked.contains(&track.id))
                        .map(|track| {
                            format!(
                                "{}-{} {}",
                                track.disc_number, track.track_number, track.title
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("; ");
                    tracing::info!(
                        album_id = album.id,
                        optional = marked.len(),
                        tracks = %cider_common::redact::log_excerpt(&tracks),
                        "music track refresh made the tracks that are not on the standard edition optional",
                    );
                }
                TickMetrics {
                    judged: 1,
                    made_optional: marked.len(),
                    ..TickMetrics::default()
                }
            })
    }

    // A provider or storage failure is counted and leaves the album unstamped.
    async fn refresh_album(&self, album: &Album, release_group: &MbId) -> TickMetrics {
        match self.storage.tracks().by_album(album.id).await {
            Ok(stored) if stored.is_empty() => self.populate(album, release_group).await,
            Ok(stored) => match self.storage.albums().edition(album.id).await {
                // The library scan compared the album with its standard edition
                // when it filled it from this release.
                Ok(Some(AlbumEdition::Release(release))) => {
                    let listed = self.provider.edition_tracks(&release).await;
                    self.refresh_held(album, release_group, &stored, listed, false)
                        .await
                }
                Ok(Some(AlbumEdition::Standard) | None) => {
                    let listed = self.provider.album_tracks(release_group).await;
                    self.refresh_held(album, release_group, &stored, listed, album.monitored)
                        .await
                }
                Err(err) => {
                    tracing::warn!(album_id = album.id, error = %err, "music track refresh could not read the album's edition");
                    TickMetrics::failure()
                }
            },
            Err(err) => {
                tracing::warn!(album_id = album.id, error = %err, "music track refresh could not read existing tracks");
                TickMetrics::failure()
            }
        }
    }

    async fn refresh_held(
        &self,
        album: &Album,
        release_group: &MbId,
        stored: &[Track],
        listed: Result<Vec<TrackMetadata>, MetadataError>,
        compare: bool,
    ) -> TickMetrics {
        match listed {
            Ok(listed) if listed.is_empty() => awaiting_tracklist(album, release_group),
            Ok(listed) => {
                let mut metrics = if compare {
                    self.judge(album, stored, &listed).await
                } else {
                    TickMetrics::default()
                };
                metrics.merge(self.refill(album, stored, &listed).await);
                metrics
            }
            Err(MetadataError::NotFound) => {
                tracing::info!(
                    album_id = album.id,
                    release_group = release_group.as_str(),
                    "music track refresh stamped an album whose tracklist the provider no longer knows",
                );
                let gone = TickMetrics {
                    not_found: 1,
                    ..TickMetrics::default()
                };
                let mut metrics = if compare {
                    self.mark_extras(album, &[]).await
                } else {
                    TickMetrics::default()
                };
                metrics.merge(self.stamp(album, gone).await);
                metrics
            }
            Err(err) => fetch_failed(album, release_group, &err),
        }
    }

    async fn populate(&self, album: &Album, release_group: &MbId) -> TickMetrics {
        match self.provider.album_tracks(release_group).await {
            Ok(listed) if listed.is_empty() => awaiting_tracklist(album, release_group),
            Ok(listed) => self.populate_listed(album, &listed).await,
            // MusicBrainz also answers `NotFound` for a release group that has no
            // release yet or may restore one it dropped, so the stamp holds a
            // track-less album only until its artist's next discography check.
            Err(MetadataError::NotFound) => {
                tracing::info!(
                    album_id = album.id,
                    release_group = release_group.as_str(),
                    "music track refresh found no release of an album at the provider; it is tried again after the artist's weekly discography re-check",
                );
                let missed = TickMetrics {
                    not_found: 1,
                    ..TickMetrics::default()
                };
                self.stamp(album, missed).await
            }
            Err(err) => fetch_failed(album, release_group, &err),
        }
    }

    async fn populate_listed(&self, album: &Album, listed: &[TrackMetadata]) -> TickMetrics {
        let mut metrics = self.fill(album, &full_plan(album, listed)).await;
        if metrics.errored == 0 {
            // Every track just came from the standard edition.
            metrics.merge(self.mark_extras(album, &[]).await);
        }
        metrics
    }

    async fn refill(
        &self,
        album: &Album,
        stored: &[Track],
        listed: &[TrackMetadata],
    ) -> TickMetrics {
        match refill::agreement(stored, listed) {
            Ok(()) => {
                let missing = refill::missing_recordings(stored, listed);
                match self.home_folder(album.id, &missing).await {
                    Ok(home) => {
                        let plan = refill::plan_fill(album.id, stored, listed, home.as_ref());
                        self.fill(album, &plan).await
                    }
                    Err(err) => {
                        tracing::warn!(album_id = album.id, error = %err, "music track refill could not read the album's files");
                        TickMetrics::failure()
                    }
                }
            }
            Err(disagreement) => {
                tracing::info!(
                    album_id = album.id,
                    ?disagreement,
                    "music track refill left an album whose tracks disagree with the provider",
                );
                let mismatched = TickMetrics {
                    mismatched: 1,
                    ..TickMetrics::default()
                };
                self.stamp(album, mismatched).await
            }
        }
    }

    async fn home_folder(
        &self,
        album_id: i64,
        missing: &[MbId],
    ) -> Result<Option<HomeFolder>, StorageError> {
        if missing.is_empty() {
            return Ok(None);
        }
        let track_files = self.storage.track_files();
        let own = track_files.own_file_paths(album_id).await?;
        let usable = match refill::home_folder(&own, &self.music_roots) {
            Some(path) => {
                let own_files_there = track_files.own_files_under(&path).await?;
                refill::home_is_usable(album_id, missing, &own_files_there).then_some(path)
            }
            None => None,
        };
        match usable {
            Some(path) => {
                let files = self.recording_files_in(&path, missing).await?;
                let others_own_files = self.others_own_files_in(&path, album_id, &files).await?;
                Ok(Some(HomeFolder {
                    path,
                    files,
                    others_own_files,
                }))
            }
            None => Ok(None),
        }
    }

    async fn others_own_files_in(
        &self,
        folder: &str,
        album_id: i64,
        files: &HashMap<MbId, Vec<RecordingFile>>,
    ) -> Result<HashMap<i64, Vec<String>>, StorageError> {
        let others: BTreeSet<i64> = files
            .values()
            .flatten()
            .map(|file| file.album_id)
            .filter(|other| *other != album_id)
            .collect();
        let mut own_files = HashMap::new();
        for other in others {
            let inside: Vec<String> = self
                .storage
                .track_files()
                .own_file_paths(other)
                .await?
                .into_iter()
                .filter(|path| {
                    refill::album_folder(path, &self.music_roots).as_deref() == Some(folder)
                })
                .collect();
            own_files.insert(other, inside);
        }
        Ok(own_files)
    }

    async fn recording_files_in(
        &self,
        folder: &str,
        missing: &[MbId],
    ) -> Result<HashMap<MbId, Vec<RecordingFile>>, StorageError> {
        let mut by_recording = HashMap::new();
        for recording in missing {
            let inside: Vec<_> = self
                .storage
                .track_files()
                .files_for_recording(recording)
                .await?
                .into_iter()
                .filter(|file| {
                    refill::album_folder(&file.path, &self.music_roots).as_deref() == Some(folder)
                })
                .collect();
            if !inside.is_empty() {
                by_recording.insert(recording.clone(), inside);
            }
        }
        Ok(by_recording)
    }

    async fn fill(&self, album: &Album, plan: &FillPlan) -> TickMetrics {
        match self.try_fill(album, plan).await {
            Ok(metrics) => metrics,
            Err(err) => {
                tracing::warn!(album_id = album.id, error = %err, "music track refresh could not fill an album; retrying next tick");
                TickMetrics::failure()
            }
        }
    }

    async fn try_fill(&self, album: &Album, plan: &FillPlan) -> Result<TickMetrics, StorageError> {
        if plan.tracks.is_empty() {
            if 0 < plan.unproven + plan.duplicates {
                tracing::info!(
                    album_id = album.id,
                    unproven = plan.unproven,
                    duplicates = plan.duplicates,
                    "music track refill left free slots unfilled",
                );
            }
            Ok(self.stamp(album, TickMetrics::default()).await)
        } else {
            let fill = self
                .storage
                .tracks()
                .fill_album(album.id, &plan.tracks, self.now)
                .await?;
            tracing::info!(
                album_id = album.id,
                inserted = fill.inserted,
                relinked = fill.relinked,
                unproven = plan.unproven,
                duplicates = plan.duplicates,
                "music track refresh filled an album",
            );
            Ok(TickMetrics {
                populated: usize::from(0 < fill.inserted),
                tracks_created: fill.inserted,
                relinked: fill.relinked,
                ..TickMetrics::default()
            })
        }
    }

    async fn stamp(&self, album: &Album, metrics: TickMetrics) -> TickMetrics {
        match self
            .storage
            .albums()
            .mark_tracks_refreshed(album.id, self.now)
            .await
        {
            Ok(()) => metrics,
            Err(err) => {
                tracing::warn!(album_id = album.id, error = %err, "music track refresh could not stamp an album");
                TickMetrics {
                    errored: metrics.errored + 1,
                    ..metrics
                }
            }
        }
    }
}

fn awaiting_tracklist(album: &Album, release_group: &MbId) -> TickMetrics {
    tracing::debug!(
        album_id = album.id,
        release_group = release_group.as_str(),
        "music track refresh left an album whose release group lists no tracks yet",
    );
    TickMetrics {
        awaiting_tracklist: 1,
        ..TickMetrics::default()
    }
}

fn full_plan(album: &Album, listed: &[TrackMetadata]) -> FillPlan {
    FillPlan {
        tracks: refill::plan_all(album.id, listed),
        ..FillPlan::default()
    }
}

fn fetch_failed(album: &Album, release_group: &MbId, err: &MetadataError) -> TickMetrics {
    tracing::warn!(
        album_id = album.id,
        release_group = release_group.as_str(),
        error = %err,
        "music track refresh could not fetch album tracks",
    );
    TickMetrics::failure()
}

/// One enrichment tick over the never-checked artists (`metadata_checked_at IS
/// NULL`), returning the per-tick metrics (also logged). A stamped
/// artist — success or absence — never reappears; a transport error is counted
/// and the artist is left for a later tick.
pub(super) async fn enrich_once(
    storage: &Storage,
    metadata: &dyn MusicMetadataProviderCore,
    enrichment: &dyn ArtistEnrichmentSource,
    library: &dyn LibraryPublisher,
    now: Timestamp,
) -> TickMetrics {
    let candidates = match storage.artists().list_needing_enrichment().await {
        Ok(artists) => artists,
        Err(err) => {
            tracing::warn!(error = %err, "music enrichment could not list candidates");
            return TickMetrics::default();
        }
    };

    let pending = candidates.len();
    let mut metrics = TickMetrics::default();
    for (index, artist) in candidates.iter().enumerate() {
        let enriched = enrich_artist(storage, metadata, enrichment, artist, now).await;
        if 0 < enriched.enriched {
            tell(library, artist.id);
        }
        metrics.merge(enriched);
        // Emit running counts during the sweep, not only at the end: a first-run
        // pass over a full library is serial at MusicBrainz's 1 req/sec, so the
        // end-of-pass summary can be 15+ minutes away. A systematic failure (e.g.
        // a Wikimedia 403 storm — every fetch errors, nothing stamps, `errored`
        // climbs while `pending` never shrinks) is then visible in the logs within
        // seconds rather than requiring a DB query.
        if (index + 1) % ENRICH_LOG_EVERY == 0 {
            tracing::info!(
                pending,
                processed = index + 1,
                enriched = metrics.enriched,
                absent = metrics.absent,
                errored = metrics.enrich_errored,
                "music enrichment progress",
            );
        }
    }

    // Skip the summary line when the library has nothing to enrich, so the
    // steady state does not log an all-zero line every tick (the track-refresh
    // tick line already confirms the loop is alive).
    if pending > 0 {
        tracing::info!(
            pending,
            enriched = metrics.enriched,
            absent = metrics.absent,
            errored = metrics.enrich_errored,
            "music enrichment tick complete",
        );
    }
    metrics
}

// A completed lookup is stamped so it never recurs; a transport error is counted and left unstamped for a later tick.
async fn enrich_artist(
    storage: &Storage,
    metadata: &dyn MusicMetadataProviderCore,
    enrichment: &dyn ArtistEnrichmentSource,
    artist: &Artist,
    now: Timestamp,
) -> TickMetrics {
    // No MBID → the QID can never be resolved; stamp absence so the artist stops
    // recurring rather than being re-listed every tick forever.
    let Some(mb_id) = artist.mb_id.clone() else {
        return stamp_absence(storage, artist.id, now).await;
    };
    let wikidata_qid = match metadata.get_artist_by_mbid(&mb_id).await {
        Ok(meta) => meta.wikidata_qid,
        // An unknown MBID is terminal (it will not gain a record): treat as
        // absence and stamp.
        Err(MetadataError::NotFound) => None,
        Err(err) => {
            tracing::warn!(artist_id = artist.id, error = %err, "music enrichment MusicBrainz lookup failed; retrying next tick");
            return TickMetrics {
                enrich_errored: 1,
                ..TickMetrics::default()
            };
        }
    };
    let Some(qid) = wikidata_qid else {
        return stamp_absence(storage, artist.id, now).await;
    };

    match enrichment.fetch_artist(&qid).await {
        Ok(result) => {
            let has_data = result.image_url.is_some()
                || result.bio.is_some()
                || result.bio_source_url.is_some();
            let record = to_storage_enrichment(result);
            if let Err(err) = storage
                .artists()
                .record_enrichment(artist.id, &record, now)
                .await
            {
                tracing::warn!(artist_id = artist.id, error = %err, "music enrichment could not persist result");
                return TickMetrics {
                    enrich_errored: 1,
                    ..TickMetrics::default()
                };
            }
            if has_data {
                TickMetrics {
                    enriched: 1,
                    ..TickMetrics::default()
                }
            } else {
                TickMetrics {
                    absent: 1,
                    ..TickMetrics::default()
                }
            }
        }
        Err(err) => {
            tracing::warn!(artist_id = artist.id, error = %err, "music enrichment Wikimedia transport error; retrying next tick");
            TickMetrics {
                enrich_errored: 1,
                ..TickMetrics::default()
            }
        }
    }
}

// A persist failure is counted as a transport error (the artist stays a candidate and retries).
async fn stamp_absence(storage: &Storage, artist_id: i64, now: Timestamp) -> TickMetrics {
    match storage
        .artists()
        .record_enrichment(artist_id, &StoredEnrichment::default(), now)
        .await
    {
        Ok(()) => TickMetrics {
            absent: 1,
            ..TickMetrics::default()
        },
        Err(err) => {
            tracing::warn!(artist_id, error = %err, "music enrichment could not stamp absence");
            TickMetrics {
                enrich_errored: 1,
                ..TickMetrics::default()
            }
        }
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use std::fs;
    use std::sync::Arc;

    use jiff::Timestamp;
    use serde_json::Value;
    use wiremock::matchers::{method, path, query_param, query_param_is_missing};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use cider_core::{
        AlbumEdition, AlbumMetadata, ArtistMetadata, EditionExtra, MbId, MediaType, QualityTier,
        ReleaseType, TrackMetadata,
    };
    use cider_events::{LibraryChange, LibraryChangeAction, NoopLibraryPublisher};
    use cider_storage::repo::ArtistEnrichment as StoredEnrichment;
    use cider_storage::test_util::{self, Placement, TestStorage, at, storage};
    use cider_storage::{
        AlbumUpdate, ArtistUpdate, EditionTrack, NewAlbum, NewArtist, NewTrack, Storage,
    };
    use cider_test_support::fake_music_metadata::MusicCall;
    use cider_test_support::{
        FakeEnrichmentSource, FakeFailure, FakeMusicMetadataProvider, clear_insert_fault,
        clear_tracks_refreshed, fail_inserts_matching, fail_updates,
    };

    use cider_common::base_url::BaseUrl;
    use cider_metadata::MusicMetadataProviderCore;
    use cider_metadata::musicbrainz::{MusicBrainzConfig, MusicBrainzProvider};
    use cider_metadata::wikimedia::ArtistEnrichment;

    use super::{TickMetrics, enrich_once, refresh_artist_tracks, refresh_once};
    use crate::library_publisher::test::RecordingLibrary;
    use crate::music::test::{ALBUM_RG, ARTIST_MBID, music_quality_profile};

    const ENRICH_QID: &str = "Q11649";

    enum EnrichOutcome {
        Data(ArtistEnrichment),
        Absent,
        // A transport failure (the caller must not stamp).
        Transport,
    }

    fn enrichment_fake(outcome: EnrichOutcome) -> FakeEnrichmentSource {
        match outcome {
            EnrichOutcome::Data(enrichment) => {
                FakeEnrichmentSource::new().with_enrichment(enrichment)
            }
            EnrichOutcome::Absent => FakeEnrichmentSource::new(),
            EnrichOutcome::Transport => {
                FakeEnrichmentSource::new().failing(FakeFailure::RateLimited)
            }
        }
    }

    // A stored or expected track as `(disc, number, title, recording mb_id)`.
    type Slot = (u16, u16, String, Option<String>);

    fn failing_music(failure: &FakeFailure) -> FakeMusicMetadataProvider {
        [
            MusicCall::SearchArtist,
            MusicCall::SearchReleaseGroup,
            MusicCall::Artist,
            MusicCall::ArtistReleaseGroups,
            MusicCall::ReleaseGroup,
            MusicCall::AlbumTracks,
            MusicCall::Editions,
            MusicCall::EditionTracks,
        ]
        .into_iter()
        .fold(FakeMusicMetadataProvider::new(), |fake, call| {
            fake.failing(call, failure.clone())
        })
    }

    fn unreachable_provider() -> FakeMusicMetadataProvider {
        failing_music(&FakeFailure::RateLimited)
    }

    fn gone_provider() -> FakeMusicMetadataProvider {
        failing_music(&FakeFailure::NotFound)
    }

    fn filling_mid_adoption(
        inner: FakeMusicMetadataProvider,
        storage: &Storage,
        album_id: i64,
    ) -> FakeMusicMetadataProvider {
        let storage = storage.clone();
        inner.before_each_call(Arc::new(move |call| {
            let storage = storage.clone();
            Box::pin(async move {
                if call == MusicCall::Editions {
                    storage
                        .tracks()
                        .create(&NewTrack {
                            album_id,
                            mb_id: None,
                            disc_number: 1,
                            track_number: 1,
                            title: "Sheep".to_owned(),
                            duration_ms: None,
                        })
                        .await
                        .expect("the refresh's track is inserted");
                }
            })
        }))
    }

    fn provider_with_qid(qid: Option<&str>) -> FakeMusicMetadataProvider {
        FakeMusicMetadataProvider::new().with_artist(ArtistMetadata {
            mb_id: mbid(ARTIST_MBID),
            name: "Pink Floyd".to_owned(),
            sort_name: Some("Pink Floyd".to_owned()),
            disambiguation: None,
            country: Some("GB".to_owned()),
            genres: Vec::new(),
            wikidata_qid: qid.map(str::to_owned),
        })
    }

    fn full_enrichment() -> ArtistEnrichment {
        ArtistEnrichment {
            image_url: Some(
                "https://commons.wikimedia.org/wiki/Special:FilePath/x.png?width=344".to_owned(),
            ),
            bio: Some("An English rock band.".to_owned()),
            bio_source_url: Some("https://en.wikipedia.org/wiki/Pink_Floyd".to_owned()),
        }
    }

    async fn seed_one_artist(storage: &Storage) -> i64 {
        seed_artist(storage, &[(ALBUM_RG, true)]).await;
        storage
            .artists()
            .list_needing_enrichment()
            .await
            .expect("candidates")
            .into_iter()
            .find(|artist| artist.mb_id.as_ref().map(cider_core::MbId::as_str) == Some(ARTIST_MBID))
            .expect("seeded artist")
            .id
    }

    // Seed several never-checked monitored artists under one shared root + quality profile (avoiding the per-artist unique-path collision).
    async fn seed_candidates(storage: &Storage, mbids: &[&str]) -> Vec<i64> {
        let placement = Placement::seed(storage, "/music", music_quality_profile()).await;
        let metadata = storage
            .metadata_profiles()
            .list()
            .await
            .expect("metadata profiles")
            .first()
            .expect("a seeded metadata profile")
            .id;
        let mut ids = Vec::new();
        for mb in mbids {
            let artist = storage
                .artists()
                .create(&NewArtist {
                    mb_id: Some(mbid(mb)),
                    added_at: at(2),
                    ..test_util::new_artist(&format!("Artist {mb}"), placement, metadata)
                })
                .await
                .expect("artist");
            ids.push(artist.id);
        }
        ids
    }

    fn provider_with_qids(mbids: &[&str], qid: &str) -> FakeMusicMetadataProvider {
        let mut provider = FakeMusicMetadataProvider::new();
        for mb in mbids {
            provider = provider.with_artist(ArtistMetadata {
                mb_id: mbid(mb),
                name: "Artist".to_owned(),
                sort_name: Some("Artist".to_owned()),
                disambiguation: None,
                country: None,
                genres: Vec::new(),
                wikidata_qid: Some(qid.to_owned()),
            });
        }
        provider
    }

    const ALBUM_RG_2: &str = "a1b2c3d4-0000-4000-8000-000000000002";
    // MusicBrainz recording ids. `REC_*` recordings are ones a test stores on
    // some album; `NEW_*` recordings are held by no album in the library.
    const REC_1: &str = "11111111-1111-4111-8111-000000000001";
    const REC_2: &str = "11111111-1111-4111-8111-000000000002";
    const REC_3: &str = "11111111-1111-4111-8111-000000000003";
    const REC_4: &str = "11111111-1111-4111-8111-000000000004";
    const NEW_1: &str = "22222222-2222-4222-8222-000000000001";
    const NEW_2: &str = "22222222-2222-4222-8222-000000000002";
    const NEW_3: &str = "22222222-2222-4222-8222-000000000003";

    const MISSED_AT: Timestamp = Timestamp::constant(1_794_600_000, 0);
    const NEXT_TICK: Timestamp = Timestamp::constant(1_794_600_900, 0);
    // The first second an artist checked at `MISSED_AT` is due again.
    const NEXT_WEEK: Timestamp = Timestamp::constant(1_795_204_801, 0);

    fn mbid(raw: &str) -> MbId {
        MbId::try_from(raw).expect("mbid")
    }

    pub async fn seed_artist(storage: &Storage, albums: &[(&str, bool)]) -> Vec<i64> {
        let placement = Placement::seed(storage, "/music", music_quality_profile()).await;
        let metadata = storage
            .metadata_profiles()
            .list()
            .await
            .expect("metadata profiles")
            .first()
            .expect("a seeded metadata profile")
            .id;
        let artist = storage
            .artists()
            .create(&NewArtist {
                mb_id: Some(mbid(ARTIST_MBID)),
                added_at: at(2),
                ..test_util::new_artist("Pink Floyd", placement, metadata)
            })
            .await
            .expect("artist");
        let mut ids = Vec::new();
        for (rg, monitored) in albums {
            let album = storage
                .albums()
                .create(&NewAlbum {
                    artist_id: artist.id,
                    mb_id: Some(mbid(rg)),
                    title: format!("Album {rg}"),
                    release_type: ReleaseType::Album,
                    released_at: Some(at(100)),
                    monitored: *monitored,
                })
                .await
                .expect("album");
            ids.push(album.id);
        }
        ids
    }

    fn track(disc: u16, number: u16, title: &str) -> TrackMetadata {
        TrackMetadata {
            mb_id: None,
            disc_number: disc,
            track_number: number,
            title: title.to_owned(),
            artist_credit: "Pink Floyd".to_owned(),
            duration_ms: Some(200_000),
        }
    }

    fn provider_with_album_tracks(
        rg: &str,
        tracks: Vec<TrackMetadata>,
    ) -> FakeMusicMetadataProvider {
        FakeMusicMetadataProvider::new()
            .with_artist(ArtistMetadata {
                mb_id: mbid(ARTIST_MBID),
                name: "Pink Floyd".to_owned(),
                sort_name: Some("Pink Floyd".to_owned()),
                disambiguation: None,
                country: Some("GB".to_owned()),
                genres: Vec::new(),
                wikidata_qid: None,
            })
            .with_release_groups(
                &mbid(ARTIST_MBID),
                vec![AlbumMetadata {
                    mb_id: mbid(rg),
                    title: "Animals".to_owned(),
                    release_type: ReleaseType::Album,
                    year: Some(1977),
                }],
            )
            .with_tracks(&mbid(rg), tracks)
    }

    #[tokio::test]
    async fn tick_populates_a_monitored_albums_tracks() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
        let provider = provider_with_album_tracks(
            ALBUM_RG,
            vec![track(1, 1, "Pigs on the Wing 1"), track(1, 2, "Dogs")],
        );

        let metrics = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

        assert_eq!(1, metrics.considered, "one track-less monitored album");
        assert_eq!(1, metrics.populated, "the album was populated");
        assert_eq!(2, metrics.tracks_created, "two track rows created");
        assert_eq!(0, metrics.errored, "no errors");

        let tracks = storage
            .tracks()
            .by_album(album_ids[0])
            .await
            .expect("tracks");
        assert_eq!(2, tracks.len(), "two tracks persisted");
        assert_eq!(1, tracks[0].track_number);
        assert_eq!("Pigs on the Wing 1", tracks[0].title);
        assert_eq!(2, tracks[1].track_number);
    }

    #[tokio::test]
    async fn an_artist_just_added_gets_its_albums_tracklists_for_its_first_search() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
        let artist_id = storage
            .albums()
            .by_id(album_ids[0])
            .await
            .expect("album read")
            .expect("album")
            .artist_id;
        let provider = provider_with_album_tracks(
            ALBUM_RG,
            vec![track(1, 1, "Pigs on the Wing 1"), track(1, 2, "Dogs")],
        );

        refresh_artist_tracks(&storage, &provider, artist_id, at(10_000))
            .await
            .expect("the tracklists fill");

        let wanted = storage
            .tracks()
            .wanted_by_album(album_ids[0])
            .await
            .expect("wanted tracks");
        assert_eq!(
            vec!["Pigs on the Wing 1".to_owned(), "Dogs".to_owned()],
            wanted
                .into_iter()
                .map(|track| track.title)
                .collect::<Vec<_>>(),
            "the album now wants both tracks, so a search finds something to look for",
        );
    }

    // An artist's discography is re-checked weekly: an album MusicBrainz
    // lists for the artist since its add, released after it, joins the library
    // monitored.
    #[tokio::test]
    async fn an_artists_new_album_joins_the_library_monitored() {
        const NEW_RG: &str = "a1b2c3d4-0000-4000-8000-0000000000a9";
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
        let artist_id = storage
            .albums()
            .by_id(album_ids[0])
            .await
            .expect("read the album")
            .expect("the album exists")
            .artist_id;
        let provider = provider_with_album_tracks(ALBUM_RG, vec![track(1, 1, "A")])
            .with_release_groups(
                &mbid(ARTIST_MBID),
                vec![
                    AlbumMetadata {
                        mb_id: mbid(ALBUM_RG),
                        title: "Animals".to_owned(),
                        release_type: ReleaseType::Album,
                        year: Some(1977),
                    },
                    AlbumMetadata {
                        mb_id: mbid(NEW_RG),
                        title: "A New Album".to_owned(),
                        release_type: ReleaseType::Album,
                        year: Some(2026),
                    },
                ],
            );

        let library = RecordingLibrary::default();
        refresh_once(&storage, &provider, &library, at(1_794_600_000)).await;

        assert_eq!(
            [LibraryChangeAction::Added, LibraryChangeAction::Changed]
                .map(|action| LibraryChange::new(MediaType::Music, action, artist_id))
                .to_vec(),
            library.told(),
            "open pages are told the artist gained an album, and again once its tracks are read",
        );
        let albums = storage
            .albums()
            .by_artist(artist_id)
            .await
            .expect("the artist's albums");
        assert_eq!(
            vec![(Some(mbid(NEW_RG)), true)],
            albums
                .into_iter()
                .filter(|album| album.mb_id.as_ref() != Some(&mbid(ALBUM_RG)))
                .map(|album| (album.mb_id, album.monitored))
                .collect::<Vec<_>>(),
            "the new album is in the library, monitored",
        );
    }

    const NEW_ALBUM_RG: &str = "a1b2c3d4-0000-4000-8000-0000000000c1";
    const NEW_SINGLE_RG: &str = "a1b2c3d4-0000-4000-8000-0000000000c2";

    // The artist's held album, a new album and a new single, all released after
    // the artist's add.
    fn discography_with_new_releases() -> FakeMusicMetadataProvider {
        provider_with_album_tracks(NEW_ALBUM_RG, vec![track(1, 1, "New")]).with_release_groups(
            &mbid(ARTIST_MBID),
            vec![
                AlbumMetadata {
                    mb_id: mbid(ALBUM_RG),
                    title: "Animals".to_owned(),
                    release_type: ReleaseType::Album,
                    year: Some(1977),
                },
                AlbumMetadata {
                    mb_id: mbid(NEW_ALBUM_RG),
                    title: "A New Album".to_owned(),
                    release_type: ReleaseType::Album,
                    year: Some(2026),
                },
                AlbumMetadata {
                    mb_id: mbid(NEW_SINGLE_RG),
                    title: "A New Single".to_owned(),
                    release_type: ReleaseType::Single,
                    year: Some(2026),
                },
            ],
        )
    }

    async fn put_on_profile(storage: &Storage, artist_id: i64, name: &str) {
        let profile = storage
            .metadata_profiles()
            .list()
            .await
            .expect("profiles")
            .into_iter()
            .find(|profile| profile.name == name)
            .expect("the seeded profile")
            .id;
        storage
            .artists()
            .update(
                artist_id,
                &ArtistUpdate {
                    metadata_profile_id: Some(profile),
                    ..ArtistUpdate::default()
                },
            )
            .await
            .expect("the artist takes the profile");
    }

    async fn new_releases(storage: &Storage, artist_id: i64) -> Vec<(Option<MbId>, bool)> {
        let mut added: Vec<(Option<MbId>, bool)> = storage
            .albums()
            .by_artist(artist_id)
            .await
            .expect("the artist's albums")
            .into_iter()
            .filter(|album| album.mb_id.as_ref() != Some(&mbid(ALBUM_RG)))
            .map(|album| (album.mb_id, album.monitored))
            .collect();
        added.sort();
        added
    }

    #[tokio::test]
    async fn the_recheck_covers_an_artist_with_no_monitored_album() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, false)]).await;
        let artist_id = seeded_artist_id(&storage, album_ids[0]).await;
        put_on_profile(&storage, artist_id, "Albums only").await;

        super::discography::recheck_due(
            &storage,
            &discography_with_new_releases(),
            &NoopLibraryPublisher,
            at(1_794_600_000),
        )
        .await;

        assert_eq!(
            vec![
                (Some(mbid(NEW_ALBUM_RG)), true),
                (Some(mbid(NEW_SINGLE_RG)), false)
            ],
            new_releases(&storage, artist_id).await,
            "the artist with no monitored album is re-checked: its new album joins monitored \
             and its new single unmonitored",
        );
    }

    #[tokio::test]
    async fn an_artist_on_none_is_rechecked_and_gets_its_new_releases_unmonitored() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, false)]).await;
        let artist_id = seeded_artist_id(&storage, album_ids[0]).await;
        put_on_profile(&storage, artist_id, "None").await;

        super::discography::recheck_due(
            &storage,
            &discography_with_new_releases(),
            &NoopLibraryPublisher,
            at(1_794_600_000),
        )
        .await;

        assert_eq!(
            vec![
                (Some(mbid(NEW_ALBUM_RG)), false),
                (Some(mbid(NEW_SINGLE_RG)), false)
            ],
            new_releases(&storage, artist_id).await,
            "an artist on None still has its new releases listed, none monitored",
        );
    }

    const BOOTLEG_RG: &str = "a1b2c3d4-0000-4000-8000-0000000000c3";

    fn browsed(release_groups: &[(&str, &str)]) -> ResponseTemplate {
        let groups: Vec<Value> = release_groups
            .iter()
            .map(|(id, title)| {
                serde_json::json!({
                    "id": id,
                    "title": title,
                    "primary-type": "Album",
                    "first-release-date": "2026-03-01"
                })
            })
            .collect();
        ResponseTemplate::new(200).set_body_json(
            serde_json::json!({ "release-group-count": groups.len(), "release-groups": groups }),
        )
    }

    // The artist page lists the held album and a new one; a browse without its
    // filter would also list a new album whose releases are all bootlegs.
    async fn discography_beside_a_bootleg() -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/ws/2/release-group"))
            .and(query_param("artist", ARTIST_MBID))
            .and(query_param("release-group-status", "website-default"))
            .respond_with(browsed(&[
                (ALBUM_RG, "Animals"),
                (NEW_ALBUM_RG, "A New Album"),
            ]))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/ws/2/release-group"))
            .and(query_param_is_missing("release-group-status"))
            .respond_with(browsed(&[
                (ALBUM_RG, "Animals"),
                (NEW_ALBUM_RG, "A New Album"),
                (BOOTLEG_RG, "Live Bootleg"),
            ]))
            .expect(0)
            .mount(&server)
            .await;
        server
    }

    #[tokio::test]
    async fn the_recheck_adds_no_release_group_the_artist_page_leaves_out() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, false)]).await;
        let artist_id = seeded_artist_id(&storage, album_ids[0]).await;
        put_on_profile(&storage, artist_id, "Albums only").await;
        let musicbrainz = discography_beside_a_bootleg().await;

        super::discography::recheck_due(
            &storage,
            &musicbrainz_at(&musicbrainz),
            &NoopLibraryPublisher,
            at(1_794_600_000),
        )
        .await;

        assert_eq!(
            vec![(Some(mbid(NEW_ALBUM_RG)), true)],
            new_releases(&storage, artist_id).await,
            "the new album the artist page lists joins monitored; the bootleg-only one is \
             never added",
        );
    }

    // The artist page lists the held album alone.
    fn discography_without_the_bootleg() -> FakeMusicMetadataProvider {
        provider_with_album_tracks(ALBUM_RG, vec![track(1, 1, "A")]).with_release_groups(
            &mbid(ARTIST_MBID),
            vec![AlbumMetadata {
                mb_id: mbid(ALBUM_RG),
                title: "Animals".to_owned(),
                release_type: ReleaseType::Album,
                year: Some(1977),
            }],
        )
    }

    // An artist on Albums only holding the album its artist page lists,
    // unmonitored, and a bootleg the operator monitored.
    async fn seed_artist_beside_a_bootleg(storage: &Storage) -> i64 {
        let album_ids = seed_artist(storage, &[(ALBUM_RG, false), (BOOTLEG_RG, true)]).await;
        let artist_id = seeded_artist_id(storage, album_ids[0]).await;
        put_on_profile(storage, artist_id, "Albums only").await;
        artist_id
    }

    async fn album_flags(storage: &Storage, artist_id: i64) -> Vec<(Option<MbId>, bool)> {
        let mut flags: Vec<(Option<MbId>, bool)> = storage
            .albums()
            .by_artist(artist_id)
            .await
            .expect("the artist's albums")
            .into_iter()
            .map(|album| (album.mb_id, album.monitored))
            .collect();
        flags.sort();
        flags
    }

    async fn switch_artist_off_and_on(storage: &Storage, artist_id: i64) {
        for monitored in [false, true] {
            storage
                .artists()
                .update(
                    artist_id,
                    &ArtistUpdate {
                        monitored: Some(monitored),
                        ..ArtistUpdate::default()
                    },
                )
                .await
                .expect("the artist's switch is set");
        }
    }

    #[tokio::test]
    async fn an_artist_switch_skips_an_album_its_discography_leaves_out() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let artist_id = seed_artist_beside_a_bootleg(&storage).await;

        super::discography::recheck_due(
            &storage,
            &discography_without_the_bootleg(),
            &NoopLibraryPublisher,
            at(1_794_600_000),
        )
        .await;
        let after_recheck = album_flags(&storage, artist_id).await;
        switch_artist_off_and_on(&storage, artist_id).await;

        assert_eq!(
            (
                vec![
                    (Some(mbid(BOOTLEG_RG)), true),
                    (Some(mbid(ALBUM_RG)), false)
                ],
                vec![
                    (Some(mbid(BOOTLEG_RG)), false),
                    (Some(mbid(ALBUM_RG)), true)
                ],
            ),
            (after_recheck, album_flags(&storage, artist_id).await),
            "the re-check keeps the bootleg and its flag; the artist's switch then monitors \
             the album its page lists and not the bootleg it leaves out",
        );
    }

    async fn assert_a_refused_recheck_marks_nothing(failure: FakeFailure) {
        let TestStorage { storage, dir: _dir } = storage().await;
        let artist_id = seed_artist_beside_a_bootleg(&storage).await;
        storage
            .albums()
            .note_discography(artist_id, &[mbid(BOOTLEG_RG)])
            .await
            .expect("an earlier re-check left the held album out");

        super::discography::recheck_due(
            &storage,
            &discography_without_the_bootleg().failing(MusicCall::ArtistReleaseGroups, failure),
            &NoopLibraryPublisher,
            at(1_794_600_000),
        )
        .await;
        switch_artist_off_and_on(&storage, artist_id).await;

        assert_eq!(
            vec![
                (Some(mbid(BOOTLEG_RG)), true),
                (Some(mbid(ALBUM_RG)), false)
            ],
            album_flags(&storage, artist_id).await,
            "a re-check the provider refuses keeps every mark: the album marked left out \
             stays out of the switch, the one marked listed is monitored by it",
        );
    }

    #[tokio::test]
    async fn a_recheck_of_an_artist_listing_too_many_release_groups_marks_nothing() {
        assert_a_refused_recheck_marks_nothing(FakeFailure::TooManyReleaseGroups {
            listed: 1_200,
            limit: 1_000,
        })
        .await;
    }

    #[tokio::test]
    async fn a_recheck_of_an_artist_musicbrainz_does_not_know_marks_nothing() {
        assert_a_refused_recheck_marks_nothing(FakeFailure::NotFound).await;
    }

    #[tokio::test]
    async fn a_recheck_whose_marks_fail_leaves_the_artist_due() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let artist_id = seed_artist_beside_a_bootleg(&storage).await;
        fail_updates(&storage, "albums").await;
        let now = at(1_794_600_000);

        let metrics = super::discography::recheck_due(
            &storage,
            &discography_without_the_bootleg(),
            &NoopLibraryPublisher,
            now,
        )
        .await;
        let due = storage
            .artists()
            .discography_due(now, 4)
            .await
            .expect("the artists due")
            .into_iter()
            .map(|artist| artist.id)
            .collect::<Vec<_>>();

        assert_eq!(
            (
                TickMetrics {
                    recheck_errored: 1,
                    ..TickMetrics::default()
                },
                vec![artist_id],
            ),
            (metrics, due),
            "a re-check that cannot mark the albums is a failure, and the artist stays \
             unchecked for a later tick",
        );
    }

    // The track refresh and the search loop read the monitored artists each tick,
    // so the album the re-check adds monitored to an artist that had none gets its
    // tracks on the next tick and is then wanted.
    #[tokio::test]
    async fn an_album_the_recheck_monitors_for_an_unmonitored_artist_gets_tracks_and_is_wanted() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, false)]).await;
        let artist_id = seeded_artist_id(&storage, album_ids[0]).await;
        put_on_profile(&storage, artist_id, "Albums only").await;
        let provider = discography_with_new_releases();

        refresh_once(
            &storage,
            &provider,
            &NoopLibraryPublisher,
            at(1_794_600_000),
        )
        .await;
        refresh_once(
            &storage,
            &provider,
            &NoopLibraryPublisher,
            at(1_794_600_900),
        )
        .await;

        let new_album = storage
            .albums()
            .by_artist(artist_id)
            .await
            .expect("the artist's albums")
            .into_iter()
            .find(|album| album.mb_id.as_ref() == Some(&mbid(NEW_ALBUM_RG)))
            .expect("the re-check added the album");
        let searched_artists: Vec<i64> = storage
            .artists()
            .list_monitored()
            .await
            .expect("the monitored artists")
            .into_iter()
            .map(|artist| artist.id)
            .collect();
        let wanted: Vec<String> = storage
            .tracks()
            .wanted_without_file(new_album.id)
            .await
            .expect("the wanted tracks")
            .into_iter()
            .map(|track| track.title)
            .collect();
        assert_eq!(
            (true, vec![artist_id], vec!["New".to_owned()]),
            (new_album.monitored, searched_artists, wanted),
            "the new album is monitored, its artist is one the search loop walks, and its \
             track is filled and wanted",
        );
    }

    // An album the operator deleted stays deleted: the weekly re-check skips its
    // release group although MusicBrainz still lists it for the artist.
    #[tokio::test]
    async fn the_recheck_never_adds_back_an_album_the_operator_deleted() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true), (ALBUM_RG_2, true)]).await;
        let artist_id = storage
            .albums()
            .by_id(album_ids[0])
            .await
            .expect("read the album")
            .expect("the album exists")
            .artist_id;
        storage
            .albums()
            .delete_by_operator(album_ids[1])
            .await
            .expect("the operator deletes the second album");

        refresh_once(
            &storage,
            &two_album_discography(),
            &NoopLibraryPublisher,
            at(1_794_600_000),
        )
        .await;

        assert_eq!(
            vec![Some(mbid(ALBUM_RG))],
            release_groups_of(&storage, artist_id).await,
            "the deleted album is not added back",
        );
    }

    #[tokio::test]
    async fn the_recheck_adds_back_an_album_the_scan_removed_again() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true), (ALBUM_RG_2, true)]).await;
        let artist_id = seeded_artist_id(&storage, album_ids[0]).await;
        storage
            .albums()
            .delete(album_ids[1])
            .await
            .expect("the scan removes the album its adoption added");

        refresh_once(
            &storage,
            &two_album_discography(),
            &NoopLibraryPublisher,
            at(1_794_600_000),
        )
        .await;

        assert_eq!(
            vec![Some(mbid(ALBUM_RG_2)), Some(mbid(ALBUM_RG))],
            release_groups_of(&storage, artist_id).await,
            "the album the scan removed again is added back",
        );
    }

    fn two_album_discography() -> FakeMusicMetadataProvider {
        provider_with_album_tracks(ALBUM_RG, vec![track(1, 1, "A")]).with_release_groups(
            &mbid(ARTIST_MBID),
            vec![
                AlbumMetadata {
                    mb_id: mbid(ALBUM_RG),
                    title: "Animals".to_owned(),
                    release_type: ReleaseType::Album,
                    year: Some(1977),
                },
                AlbumMetadata {
                    mb_id: mbid(ALBUM_RG_2),
                    title: "Wish You Were Here".to_owned(),
                    release_type: ReleaseType::Album,
                    year: Some(2026),
                },
            ],
        )
    }

    async fn release_groups_of(storage: &Storage, artist_id: i64) -> Vec<Option<MbId>> {
        let mut groups = storage
            .albums()
            .by_artist(artist_id)
            .await
            .expect("the artist's albums")
            .into_iter()
            .map(|album| album.mb_id)
            .collect::<Vec<_>>();
        groups.sort();
        groups
    }

    async fn seeded_artist_id(storage: &Storage, album_id: i64) -> i64 {
        storage
            .albums()
            .by_id(album_id)
            .await
            .expect("read the album")
            .expect("the album exists")
            .artist_id
    }

    async fn due_artists(storage: &Storage, now: Timestamp) -> Vec<i64> {
        storage
            .artists()
            .discography_due(now, 10)
            .await
            .expect("the artists due")
            .into_iter()
            .map(|artist| artist.id)
            .collect()
    }

    // An artist's new album from before the year it was added, or of a
    // type its metadata profile does not allow, joins the library unmonitored.
    #[tokio::test]
    async fn an_artists_old_or_unwanted_new_album_joins_the_library_unmonitored() {
        const OLD_RG: &str = "a1b2c3d4-0000-4000-8000-0000000000b1";
        const OTHER_RG: &str = "a1b2c3d4-0000-4000-8000-0000000000b2";
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
        let artist_id = seeded_artist_id(&storage, album_ids[0]).await;
        let provider = provider_with_album_tracks(ALBUM_RG, vec![track(1, 1, "A")])
            .with_release_groups(
                &mbid(ARTIST_MBID),
                vec![
                    AlbumMetadata {
                        mb_id: mbid(ALBUM_RG),
                        title: "Animals".to_owned(),
                        release_type: ReleaseType::Album,
                        year: Some(1977),
                    },
                    AlbumMetadata {
                        mb_id: mbid(OLD_RG),
                        title: "Before the Add".to_owned(),
                        release_type: ReleaseType::Album,
                        year: Some(1969),
                    },
                    AlbumMetadata {
                        mb_id: mbid(OTHER_RG),
                        title: "Not Wanted".to_owned(),
                        release_type: ReleaseType::Other,
                        year: Some(2026),
                    },
                ],
            );

        refresh_once(
            &storage,
            &provider,
            &NoopLibraryPublisher,
            at(1_794_600_000),
        )
        .await;

        let added: Vec<(Option<MbId>, bool)> = storage
            .albums()
            .by_artist(artist_id)
            .await
            .expect("the artist's albums")
            .into_iter()
            .filter(|album| album.mb_id.as_ref() != Some(&mbid(ALBUM_RG)))
            .map(|album| (album.mb_id, album.monitored))
            .collect();
        assert_eq!(
            vec![(Some(mbid(OLD_RG)), false), (Some(mbid(OTHER_RG)), false)],
            added,
            "an album from before the artist's add year and one of a type the profile \
             does not allow join unmonitored",
        );
    }

    // An artist MusicBrainz no longer knows is stamped checked with nothing
    // added, so it is not due again for a week.
    #[tokio::test]
    async fn an_artist_musicbrainz_no_longer_knows_is_checked_with_nothing_added() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
        let artist_id = seeded_artist_id(&storage, album_ids[0]).await;
        let now = at(1_794_600_000);

        let library = RecordingLibrary::default();
        let metrics = refresh_once(&storage, &gone_provider(), &library, now).await;

        assert_eq!(
            Vec::<LibraryChange>::new(),
            library.told(),
            "a check adding nothing tells no one",
        );
        assert_eq!(
            ((1, 0, 0), vec![album_ids[0]], Vec::<i64>::new()),
            (
                (
                    metrics.discographies_checked,
                    metrics.albums_added,
                    metrics.recheck_errored
                ),
                storage
                    .albums()
                    .by_artist(artist_id)
                    .await
                    .expect("the artist's albums")
                    .into_iter()
                    .map(|album| album.id)
                    .collect::<Vec<_>>(),
                due_artists(&storage, now).await,
            ),
            "the check counts, adds nothing and stamps the artist",
        );
    }

    #[tokio::test]
    async fn an_artist_over_the_release_group_limit_is_stamped_and_not_due_again() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
        let artist_id = seeded_artist_id(&storage, album_ids[0]).await;
        let now = at(1_794_600_000);
        let provider = gone_provider().failing(
            MusicCall::ArtistReleaseGroups,
            FakeFailure::TooManyReleaseGroups {
                listed: 1_500,
                limit: 1_000,
            },
        );

        let metrics = refresh_once(&storage, &provider, &NoopLibraryPublisher, now).await;

        assert_eq!(
            ((1, 0, 0), vec![album_ids[0]], Vec::<i64>::new()),
            (
                (
                    metrics.discographies_checked,
                    metrics.albums_added,
                    metrics.recheck_errored
                ),
                storage
                    .albums()
                    .by_artist(artist_id)
                    .await
                    .expect("the artist's albums")
                    .into_iter()
                    .map(|album| album.id)
                    .collect::<Vec<_>>(),
                due_artists(&storage, now).await,
            ),
            "the check counts, adds nothing and stamps the artist",
        );
    }

    // A provider failure leaves the artist unchecked, so the next tick reads it
    // again.
    #[tokio::test]
    async fn a_provider_failure_leaves_the_artist_due() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
        let artist_id = seeded_artist_id(&storage, album_ids[0]).await;
        let now = at(1_794_600_000);

        let metrics = refresh_once(
            &storage,
            &unreachable_provider(),
            &NoopLibraryPublisher,
            now,
        )
        .await;

        assert_eq!(
            ((0, 1), vec![artist_id]),
            (
                (metrics.discographies_checked, metrics.recheck_errored),
                due_artists(&storage, now).await,
            ),
            "the failed check is counted and the artist stays due",
        );
    }

    #[tokio::test]
    async fn a_release_group_another_artist_holds_stays_with_that_artist() {
        const OTHER_ARTIST_MBID: &str = "83d91898-7763-47d7-b03b-b92132375c48";
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
        let artist = storage
            .artists()
            .by_id(seeded_artist_id(&storage, album_ids[0]).await)
            .await
            .expect("read the artist")
            .expect("the artist exists");
        let other = storage
            .artists()
            .create(&NewArtist {
                mb_id: Some(mbid(OTHER_ARTIST_MBID)),
                sort_name: "Waters, Roger".to_owned(),
                added_at: at(2),
                ..test_util::new_artist(
                    "Roger Waters",
                    Placement {
                        root_folder_id: artist.root_folder_id,
                        quality_profile_id: artist.quality_profile_id,
                    },
                    artist.metadata_profile_id,
                )
            })
            .await
            .expect("the other artist");
        let shared = storage
            .albums()
            .create(&NewAlbum {
                artist_id: other.id,
                mb_id: Some(mbid(ALBUM_RG_2)),
                title: "The Wall".to_owned(),
                release_type: ReleaseType::Album,
                released_at: Some(at(100)),
                monitored: false,
            })
            .await
            .expect("the other artist's album");
        let provider = provider_with_album_tracks(ALBUM_RG, vec![track(1, 1, "A")])
            .with_release_groups(
                &mbid(ARTIST_MBID),
                vec![AlbumMetadata {
                    mb_id: mbid(ALBUM_RG_2),
                    title: "The Wall".to_owned(),
                    release_type: ReleaseType::Album,
                    year: Some(2026),
                }],
            );

        let metrics = refresh_once(
            &storage,
            &provider,
            &NoopLibraryPublisher,
            at(1_794_600_000),
        )
        .await;

        assert_eq!(
            (0, Some(other.id)),
            (
                metrics.albums_added,
                storage
                    .albums()
                    .by_id(shared.id)
                    .await
                    .expect("read the shared album")
                    .map(|album| album.artist_id),
            ),
            "the group stays the other artist's album and nothing is added",
        );
    }

    // Acceptance: a SECOND tick over an already-populated album is a no-op — only
    // track-less albums are candidates, so no duplicate rows and nothing
    // considered.
    #[tokio::test]
    async fn second_tick_does_not_repopulate() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
        let provider =
            provider_with_album_tracks(ALBUM_RG, vec![track(1, 1, "A"), track(1, 2, "B")]);

        let first = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;
        assert_eq!(2, first.tracks_created, "first tick populates");

        let second = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;
        assert_eq!(
            0, second.considered,
            "the populated album is not reconsidered"
        );
        assert_eq!(0, second.tracks_created, "no duplicate tracks");
        assert_eq!(
            2,
            storage
                .tracks()
                .by_album(album_ids[0])
                .await
                .expect("tracks")
                .len(),
            "still exactly two tracks after the second tick",
        );
    }

    // Acceptance: an UNMONITORED album is never populated (the search loop's
    // monitored gate carries to track population).
    #[tokio::test]
    async fn unmonitored_album_is_not_populated() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, false)]).await;
        let provider = provider_with_album_tracks(ALBUM_RG, vec![track(1, 1, "A")]);

        let metrics = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

        assert_eq!(
            0, metrics.considered,
            "an unmonitored album is not a candidate"
        );
        assert_eq!(0, metrics.tracks_created, "nothing populated");
        assert!(
            storage
                .tracks()
                .by_album(album_ids[0])
                .await
                .expect("tracks")
                .is_empty(),
            "the unmonitored album stays track-less",
        );
    }

    // Fail-closed: an empty provider track list is not an error and fabricates no
    // tracks — the album is left track-less for a later tick to retry, never a
    // partial/fabricated list, never an abort.
    #[tokio::test]
    async fn empty_provider_list_fabricates_no_tracks() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
        // An empty provider yields an empty `album_tracks` list for the album's
        // release group — the "provider knows nothing yet" path.
        let provider = FakeMusicMetadataProvider::new();

        let metrics = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

        assert_eq!(1, metrics.considered, "the album is still a candidate");
        assert_eq!(0, metrics.populated, "no tracks to populate");
        assert_eq!(0, metrics.tracks_created);
        assert_eq!(0, metrics.errored, "an empty list is not an error");
        assert_eq!(
            1, metrics.awaiting_tracklist,
            "the album is counted as awaiting its tracklist"
        );
        assert!(
            storage
                .tracks()
                .by_album(album_ids[0])
                .await
                .expect("tracks")
                .is_empty(),
            "no tracks fabricated from an empty provider list",
        );
    }

    // The walk never writes `last_search_at`: that stamp is the search loop's
    // recheck throttle, and a refresh tick runs every `rss_sync_secs`, far
    // inside the search loop's re-search floor.
    #[tokio::test]
    async fn tick_leaves_the_search_stamp_untouched() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let artist_id = seed_one_artist(&storage).await;
        storage
            .artists()
            .mark_searched(artist_id, at(1_000))
            .await
            .expect("stamp a prior search");
        let provider = provider_with_album_tracks(ALBUM_RG, vec![track(1, 1, "A")]);

        let metrics = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;
        assert_eq!(1, metrics.populated, "the tick walked the artist");

        let artist = storage
            .artists()
            .by_id(artist_id)
            .await
            .expect("query")
            .expect("the artist");
        assert_eq!(
            Some(at(1_000)),
            artist.last_search_at,
            "the artist keeps the stamp its last search wrote",
        );
    }

    // With no cursor of its own, the walk stays fair because one tick reaches
    // every monitored artist: the search stamps order the walk, never bound it.
    #[tokio::test]
    async fn tick_populates_every_artist_whatever_their_search_stamps() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let mbids = [
            ARTIST_MBID,
            "a74b1b7f-71a5-4011-9441-d0b5e4122711",
            "b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d",
        ];
        let release_groups = [ALBUM_RG, ALBUM_RG_2, "a1b2c3d4-0000-4000-8000-000000000003"];
        let artist_ids = seed_candidates(&storage, &mbids).await;
        // Never searched, searched early, searched late: first, middle and last
        // in the walk order.
        for (artist_id, searched_at) in [(artist_ids[1], at(1_000)), (artist_ids[2], at(9_999))] {
            storage
                .artists()
                .mark_searched(artist_id, searched_at)
                .await
                .expect("stamp a search");
        }
        let mut provider = FakeMusicMetadataProvider::new();
        let mut album_ids = Vec::new();
        for (artist_id, rg) in artist_ids.iter().zip(release_groups) {
            let album = storage
                .albums()
                .create(&NewAlbum {
                    artist_id: *artist_id,
                    mb_id: Some(mbid(rg)),
                    title: format!("Album {rg}"),
                    release_type: ReleaseType::Album,
                    released_at: Some(at(100)),
                    monitored: true,
                })
                .await
                .expect("album");
            album_ids.push(album.id);
            provider = provider.with_tracks(&mbid(rg), vec![track(1, 1, "A")]);
        }

        let metrics = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

        // The provider lists no release group for these artists, so each
        // re-check marks the artist's one album left out.
        assert_eq!(
            TickMetrics {
                considered: 3,
                populated: 3,
                tracks_created: 3,
                judged: 3,
                discographies_checked: 3,
                albums_noted: 3,
                ..TickMetrics::default()
            },
            metrics,
            "one tick populates the track-less album of every monitored artist",
        );
        for album_id in album_ids {
            assert_eq!(
                1,
                storage
                    .tracks()
                    .by_album(album_id)
                    .await
                    .expect("tracks")
                    .len(),
                "every artist's album carries its track after the tick",
            );
        }
    }

    // An album with NO release-group mb_id cannot be populated (there is nothing
    // to query MusicBrainz with) — skipped, not considered, not errored.
    #[tokio::test]
    async fn album_without_release_group_mbid_is_skipped() {
        let TestStorage { storage, dir: _dir } = storage().await;
        // Seed an artist + an album with a NULL mb_id directly (the add path
        // always sets one, but a migrated/edited row may not).
        let placement = Placement::seed(&storage, "/music", music_quality_profile()).await;
        let metadata = storage
            .metadata_profiles()
            .list()
            .await
            .expect("metadata")
            .first()
            .expect("seeded")
            .id;
        let artist = storage
            .artists()
            .create(&NewArtist {
                mb_id: Some(mbid(ARTIST_MBID)),
                added_at: at(2),
                ..test_util::new_artist("Pink Floyd", placement, metadata)
            })
            .await
            .expect("artist");
        let album = storage
            .albums()
            .create(&NewAlbum {
                artist_id: artist.id,
                mb_id: None,
                title: "No RG".to_owned(),
                release_type: ReleaseType::Album,
                released_at: None,
                monitored: true,
            })
            .await
            .expect("album");
        let provider = provider_with_album_tracks(ALBUM_RG_2, vec![track(1, 1, "A")]);
        storage
            .artists()
            .mark_discography_checked(artist.id, at(10_000))
            .await
            .expect("the discography is current");

        let metrics = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

        assert_eq!(
            0, metrics.considered,
            "a mb_id-less album cannot be queried"
        );
        assert!(
            storage
                .tracks()
                .by_album(album.id)
                .await
                .expect("tracks")
                .is_empty(),
        );
    }

    // Two albums that share a MusicBrainz recording each hold their own track
    // for it. Track identity is the album slot; a recording id already stored on
    // one album must not keep it off another.
    #[tokio::test]
    async fn two_albums_sharing_a_recording_both_get_the_full_tracklist() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true), (ALBUM_RG_2, true)]).await;
        let provider = FakeMusicMetadataProvider::new()
            .with_tracks(
                &mbid(ALBUM_RG),
                vec![
                    recorded(1, 1, "Speak to Me", REC_1),
                    recorded(1, 2, "Breathe", REC_2),
                ],
            )
            .with_tracks(
                &mbid(ALBUM_RG_2),
                vec![
                    recorded(1, 1, "Breathe", REC_2),
                    recorded(1, 2, "Time", REC_3),
                ],
            );

        refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

        assert_eq!(
            (
                vec![
                    slot(1, 1, "Speak to Me", Some(REC_1)),
                    slot(1, 2, "Breathe", Some(REC_2)),
                ],
                vec![
                    slot(1, 1, "Breathe", Some(REC_2)),
                    slot(1, 2, "Time", Some(REC_3)),
                ],
            ),
            (
                tracklist(&storage, album_ids[0]).await,
                tracklist(&storage, album_ids[1]).await,
            ),
            "both albums hold the full provider tracklist, the shared recording included",
        );
    }

    // Repair: an album that lost a slot to the old recording UNIQUE (its
    // recording already sat on another album) is refilled on one tick and then
    // stamped, so the next tick does not revisit it.
    #[tokio::test]
    async fn a_gapped_album_is_refilled_once_then_left_alone() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true), (ALBUM_RG_2, true)]).await;
        store_tracks(&storage, album_ids[0], &[(1, 1, "Breathe", REC_2)]).await;
        store_tracks(
            &storage,
            album_ids[1],
            &[(1, 1, "Speak to Me", REC_1), (1, 3, "Time", REC_3)],
        )
        .await;
        let provider = FakeMusicMetadataProvider::new()
            .with_tracks(&mbid(ALBUM_RG), vec![recorded(1, 1, "Breathe", REC_2)])
            .with_tracks(
                &mbid(ALBUM_RG_2),
                vec![
                    recorded(1, 1, "Speak to Me", REC_1),
                    recorded(1, 2, "Breathe", REC_2),
                    recorded(1, 3, "Time", REC_3),
                ],
            );

        refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;
        let refilled = tracklist(&storage, album_ids[1]).await;
        let second = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(20_000)).await;

        assert_eq!(
            (
                vec![
                    slot(1, 1, "Speak to Me", Some(REC_1)),
                    slot(1, 2, "Breathe", Some(REC_2)),
                    slot(1, 3, "Time", Some(REC_3)),
                ],
                0,
            ),
            (refilled, second.considered),
            "the first tick fills the missing slot; the second considers no album",
        );
    }

    // Agreement check: an album whose stored recordings conflict with the
    // provider's (a different release was picked) is examined once, left
    // untouched, and stamped so it is not re-fetched every tick.
    #[tokio::test]
    async fn refill_skips_an_album_whose_tracklist_disagrees_with_the_provider() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
        store_tracks(
            &storage,
            album_ids[0],
            &[(1, 1, "Speak to Me", REC_1), (1, 3, "Time", REC_3)],
        )
        .await;
        let provider = provider_with_recordings(
            ALBUM_RG,
            vec![
                recorded(1, 1, "Other 1", NEW_1),
                recorded(1, 2, "Other 2", NEW_2),
                recorded(1, 3, "Other 3", NEW_3),
            ],
        );

        let first = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;
        let after = tracklist(&storage, album_ids[0]).await;
        let second = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(20_000)).await;

        assert_eq!(
            (
                1,
                vec![
                    slot(1, 1, "Speak to Me", Some(REC_1)),
                    slot(1, 3, "Time", Some(REC_3)),
                ],
                0,
            ),
            (first.considered, after, second.considered),
            "a disagreeing album is examined once, gains no rows, and is not reconsidered",
        );
    }

    // Fill rule: a slot past the album's highest stored track whose recording
    // no album holds is never added — only the inserts the old UNIQUE rejected,
    // or internal holes, are filled.
    #[tokio::test]
    async fn refill_never_extends_an_album_with_unknown_recordings() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
        store_tracks(
            &storage,
            album_ids[0],
            &[(1, 1, "Speak to Me", REC_1), (1, 2, "Breathe", REC_2)],
        )
        .await;
        let provider = provider_with_recordings(
            ALBUM_RG,
            vec![
                recorded(1, 1, "Speak to Me", REC_1),
                recorded(1, 2, "Breathe", REC_2),
                recorded(1, 3, "Bonus", NEW_3),
            ],
        );

        let first = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;
        let after = tracklist(&storage, album_ids[0]).await;
        let second = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(20_000)).await;

        assert_eq!(
            (
                1,
                vec![
                    slot(1, 1, "Speak to Me", Some(REC_1)),
                    slot(1, 2, "Breathe", Some(REC_2)),
                ],
                0,
            ),
            (first.considered, after, second.considered),
            "the album is examined and stamped but never gains the never-held trailing track",
        );
    }

    // Fill rule: a hole below the disc's highest stored track is filled even
    // when its recording is held by no album.
    #[tokio::test]
    async fn refill_fills_an_internal_hole_with_an_unknown_recording() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
        store_tracks(
            &storage,
            album_ids[0],
            &[(1, 1, "Speak to Me", REC_1), (1, 3, "Time", REC_3)],
        )
        .await;
        let provider = provider_with_recordings(
            ALBUM_RG,
            vec![
                recorded(1, 1, "Speak to Me", REC_1),
                recorded(1, 2, "On the Run", NEW_2),
                recorded(1, 3, "Time", REC_3),
            ],
        );

        refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

        assert_eq!(
            vec![
                slot(1, 1, "Speak to Me", Some(REC_1)),
                slot(1, 2, "On the Run", Some(NEW_2)),
                slot(1, 3, "Time", Some(REC_3)),
            ],
            tracklist(&storage, album_ids[0]).await,
            "the internal hole is filled with the provider's track",
        );
    }

    // Re-link: a second album's file is recorded on the first album's track for
    // the shared recording. Refilling the second album moves that surplus file
    // (it sits in the second album's folder) onto the new track; the first
    // album's own file stays.
    #[tokio::test]
    async fn refill_adopts_the_surplus_file_in_the_albums_folder() {
        const OWN_FILE: &str = "/music/Pink Floyd/Album A/01 Breathe.flac";
        const SURPLUS_FILE: &str = "/music/Pink Floyd/Album B/02 Breathe.flac";

        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true), (ALBUM_RG_2, true)]).await;
        let shared = store_tracks(&storage, album_ids[0], &[(1, 1, "Breathe", REC_2)]).await[0];
        store_file(&storage, shared, OWN_FILE).await;
        store_file(&storage, shared, SURPLUS_FILE).await;
        let intro = store_tracks(&storage, album_ids[1], &[(1, 1, "Speak to Me", REC_1)]).await[0];
        store_file(
            &storage,
            intro,
            "/music/Pink Floyd/Album B/01 Speak to Me.flac",
        )
        .await;
        let provider = FakeMusicMetadataProvider::new()
            .with_tracks(&mbid(ALBUM_RG), vec![recorded(1, 1, "Breathe", REC_2)])
            .with_tracks(
                &mbid(ALBUM_RG_2),
                vec![
                    recorded(1, 1, "Speak to Me", REC_1),
                    recorded(1, 2, "Breathe", REC_2),
                ],
            );

        refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

        assert_eq!(
            (vec![SURPLUS_FILE.to_owned()], vec![OWN_FILE.to_owned()]),
            (
                slot_file_paths(&storage, album_ids[1], 1, 2).await,
                file_paths(&storage, shared).await,
            ),
            "the refilled slot adopts the surplus file from its own folder and the \
             original track keeps its own file",
        );
    }

    // Re-link guard: when more than one surplus file for the recording sits in
    // the album's folder, which one belongs to the new slot is ambiguous — the
    // slot is still filled, but every file stays where it is.
    #[tokio::test]
    async fn refill_leaves_an_ambiguous_surplus_file_in_place() {
        const OWN_FILE: &str = "/music/Pink Floyd/Album A/01 Breathe.flac";
        const SURPLUS_FILE: &str = "/music/Pink Floyd/Album B/02 Breathe.flac";
        const SECOND_SURPLUS_FILE: &str = "/music/Pink Floyd/Album B/02 Breathe (Alt).flac";

        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true), (ALBUM_RG_2, true)]).await;
        let shared = store_tracks(&storage, album_ids[0], &[(1, 1, "Breathe", REC_2)]).await[0];
        store_file(&storage, shared, OWN_FILE).await;
        store_file(&storage, shared, SURPLUS_FILE).await;
        store_file(&storage, shared, SECOND_SURPLUS_FILE).await;
        let intro = store_tracks(&storage, album_ids[1], &[(1, 1, "Speak to Me", REC_1)]).await[0];
        store_file(
            &storage,
            intro,
            "/music/Pink Floyd/Album B/01 Speak to Me.flac",
        )
        .await;
        let provider = FakeMusicMetadataProvider::new()
            .with_tracks(&mbid(ALBUM_RG), vec![recorded(1, 1, "Breathe", REC_2)])
            .with_tracks(
                &mbid(ALBUM_RG_2),
                vec![
                    recorded(1, 1, "Speak to Me", REC_1),
                    recorded(1, 2, "Breathe", REC_2),
                ],
            );

        refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

        assert_eq!(
            (
                vec![
                    slot(1, 1, "Speak to Me", Some(REC_1)),
                    slot(1, 2, "Breathe", Some(REC_2)),
                ],
                Vec::<String>::new(),
                vec![
                    OWN_FILE.to_owned(),
                    SURPLUS_FILE.to_owned(),
                    SECOND_SURPLUS_FILE.to_owned(),
                ],
            ),
            (
                tracklist(&storage, album_ids[1]).await,
                slot_file_paths(&storage, album_ids[1], 1, 2).await,
                file_paths(&storage, shared).await,
            ),
            "the slot is filled but neither ambiguous surplus file moves",
        );
    }

    // The refill reaches an unmonitored album that already holds tracks (repair
    // of existing data), while a track-less unmonitored album is still never
    // populated. The walk covers monitored artists only, so a third, monitored
    // album keeps this artist in it.
    #[tokio::test]
    async fn unmonitored_album_with_tracks_is_refilled_but_trackless_is_not() {
        const MONITORED_RG: &str = "a1b2c3d4-0000-4000-8000-000000000003";

        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(
            &storage,
            &[(ALBUM_RG, false), (ALBUM_RG_2, false), (MONITORED_RG, true)],
        )
        .await;
        store_tracks(
            &storage,
            album_ids[0],
            &[(1, 1, "Speak to Me", REC_1), (1, 3, "Time", REC_3)],
        )
        .await;
        let provider = FakeMusicMetadataProvider::new()
            .with_tracks(
                &mbid(ALBUM_RG),
                vec![
                    recorded(1, 1, "Speak to Me", REC_1),
                    recorded(1, 2, "On the Run", NEW_2),
                    recorded(1, 3, "Time", REC_3),
                ],
            )
            .with_tracks(&mbid(ALBUM_RG_2), vec![recorded(1, 1, "Money", REC_4)]);

        refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

        assert_eq!(
            (
                vec![
                    slot(1, 1, "Speak to Me", Some(REC_1)),
                    slot(1, 2, "On the Run", Some(NEW_2)),
                    slot(1, 3, "Time", Some(REC_3)),
                ],
                Vec::<Slot>::new(),
            ),
            (
                tracklist(&storage, album_ids[0]).await,
                tracklist(&storage, album_ids[1]).await,
            ),
            "the unmonitored album with tracks is refilled; the track-less one stays empty",
        );
    }

    // Neither an empty provider tracklist nor a provider error stamps the album:
    // it stays a candidate and is refilled once the provider answers.
    #[tokio::test]
    async fn empty_provider_list_and_provider_error_leave_the_album_unstamped() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
        store_tracks(
            &storage,
            album_ids[0],
            &[(1, 1, "Speak to Me", REC_1), (1, 3, "Time", REC_3)],
        )
        .await;
        let answering = provider_with_recordings(
            ALBUM_RG,
            vec![
                recorded(1, 1, "Speak to Me", REC_1),
                recorded(1, 2, "On the Run", NEW_2),
                recorded(1, 3, "Time", REC_3),
            ],
        );

        let empty = refresh_once(
            &storage,
            &FakeMusicMetadataProvider::new(),
            &NoopLibraryPublisher,
            at(10_000),
        )
        .await;
        let errored = refresh_once(
            &storage,
            &unreachable_provider(),
            &NoopLibraryPublisher,
            at(20_000),
        )
        .await;
        refresh_once(&storage, &answering, &NoopLibraryPublisher, at(30_000)).await;

        assert_eq!(
            (
                1,
                1,
                1,
                vec![
                    slot(1, 1, "Speak to Me", Some(REC_1)),
                    slot(1, 2, "On the Run", Some(NEW_2)),
                    slot(1, 3, "Time", Some(REC_3)),
                ],
            ),
            (
                empty.considered,
                empty.awaiting_tracklist,
                errored.considered,
                tracklist(&storage, album_ids[0]).await,
            ),
            "the album is reconsidered after an empty list and after an error, then refilled",
        );
    }

    // The fill is atomic: a write failing mid-album leaves no partial rows and no
    // stamp, and the next tick completes it.
    #[tokio::test]
    async fn a_failed_fill_writes_nothing_and_retries_next_tick() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
        store_tracks(
            &storage,
            album_ids[0],
            &[(1, 1, "Speak to Me", REC_1), (1, 4, "Money", REC_4)],
        )
        .await;
        let provider = provider_with_recordings(
            ALBUM_RG,
            vec![
                recorded(1, 1, "Speak to Me", REC_1),
                recorded(1, 2, "On the Run", NEW_2),
                recorded(1, 3, "Time", NEW_3),
                recorded(1, 4, "Money", REC_4),
            ],
        );
        fail_inserts_matching(&storage, "tracks", "track_number", 3).await;

        refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;
        let after_failure = tracklist(&storage, album_ids[0]).await;
        clear_insert_fault(&storage, "tracks").await;
        refresh_once(&storage, &provider, &NoopLibraryPublisher, at(20_000)).await;

        assert_eq!(
            (
                vec![
                    slot(1, 1, "Speak to Me", Some(REC_1)),
                    slot(1, 4, "Money", Some(REC_4)),
                ],
                vec![
                    slot(1, 1, "Speak to Me", Some(REC_1)),
                    slot(1, 2, "On the Run", Some(NEW_2)),
                    slot(1, 3, "Time", Some(NEW_3)),
                    slot(1, 4, "Money", Some(REC_4)),
                ],
            ),
            (after_failure, tracklist(&storage, album_ids[0]).await),
            "the failed fill writes no row, and the retry fills both holes",
        );
    }

    // A hole is never filled with a recording the album already holds as often
    // as the provider lists it: the provider moved that recording, and a second
    // copy would duplicate a track.
    #[tokio::test]
    async fn refill_never_duplicates_a_recording_the_album_already_holds() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
        store_tracks(
            &storage,
            album_ids[0],
            &[(1, 1, "Speak to Me", REC_1), (1, 3, "Time", REC_3)],
        )
        .await;
        let provider = provider_with_recordings(
            ALBUM_RG,
            vec![
                track(1, 1, "Speak to Me"),
                recorded(1, 2, "Speak to Me (Reprise)", REC_1),
                recorded(1, 3, "Time", REC_3),
            ],
        );

        let first = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;
        let after = tracklist(&storage, album_ids[0]).await;
        let second = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(20_000)).await;

        assert_eq!(
            (
                vec![
                    slot(1, 1, "Speak to Me", Some(REC_1)),
                    slot(1, 3, "Time", Some(REC_3)),
                ],
                0,
                0,
            ),
            (after, first.tracks_created, second.considered),
            "the hole stays open rather than take a second copy of a held recording, and \
             the examined album is stamped",
        );
    }

    // A release can carry one recording twice (a mixed and an unmixed disc): a
    // hole the provider fills with a recording it lists more often than the
    // album holds it is filled.
    #[tokio::test]
    async fn refill_fills_a_hole_with_a_recording_the_release_repeats() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
        store_tracks(
            &storage,
            album_ids[0],
            &[(1, 1, "Speak to Me", REC_1), (1, 3, "Time", REC_3)],
        )
        .await;
        let provider = provider_with_recordings(
            ALBUM_RG,
            vec![
                recorded(1, 1, "Speak to Me", REC_1),
                recorded(1, 2, "Speak to Me (Unmixed)", REC_1),
                recorded(1, 3, "Time", REC_3),
            ],
        );

        refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

        assert_eq!(
            vec![
                slot(1, 1, "Speak to Me", Some(REC_1)),
                slot(1, 2, "Speak to Me (Unmixed)", Some(REC_1)),
                slot(1, 3, "Time", Some(REC_3)),
            ],
            tracklist(&storage, album_ids[0]).await,
            "the release's repeat of a recording fills its own slot",
        );
    }

    // Agreement also covers the disc layout: an album whose disc numbers differ
    // from the provider's is a different release — stamped, never filled.
    #[tokio::test]
    async fn refill_skips_when_the_disc_layout_differs() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
        store_tracks(
            &storage,
            album_ids[0],
            &[(1, 1, "Speak to Me", REC_1), (1, 3, "Time", REC_3)],
        )
        .await;
        let provider = provider_with_recordings(
            ALBUM_RG,
            vec![
                recorded(1, 1, "Speak to Me", REC_1),
                recorded(1, 2, "On the Run", NEW_2),
                recorded(1, 3, "Time", REC_3),
                recorded(2, 1, "Bonus", NEW_3),
            ],
        );

        let first = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;
        let second = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(20_000)).await;

        assert_eq!(
            (
                vec![
                    slot(1, 1, "Speak to Me", Some(REC_1)),
                    slot(1, 3, "Time", Some(REC_3)),
                ],
                1,
                0,
            ),
            (
                tracklist(&storage, album_ids[0]).await,
                first.mismatched,
                second.considered,
            ),
            "a provider listing an extra disc leaves the album untouched and stamped",
        );
    }

    // Agreement also needs every disc the provider lists to reach the stored
    // numbering: a shorter disc is a different release — stamped, never filled.
    #[tokio::test]
    async fn refill_skips_when_a_disc_is_shorter_than_the_stored_numbering() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
        store_tracks(
            &storage,
            album_ids[0],
            &[(1, 1, "Breathe", REC_2), (1, 4, "Money", REC_4)],
        )
        .await;
        let provider = provider_with_recordings(
            ALBUM_RG,
            vec![
                recorded(1, 1, "Breathe", REC_2),
                recorded(1, 2, "Other 1", NEW_1),
                recorded(1, 3, "Other 2", NEW_2),
            ],
        );

        let first = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;
        let second = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(20_000)).await;

        assert_eq!(
            (
                vec![
                    slot(1, 1, "Breathe", Some(REC_2)),
                    slot(1, 4, "Money", Some(REC_4)),
                ],
                1,
                0,
            ),
            (
                tracklist(&storage, album_ids[0]).await,
                first.mismatched,
                second.considered,
            ),
            "a provider disc shorter than the stored numbering leaves the album untouched \
             and stamped",
        );
    }

    // MusicBrainz merges duplicate recordings, so a stored recording id can be
    // gone from the provider's tracklist. The same title (ignoring case) within
    // three seconds is the same track, and the album is still refilled.
    #[tokio::test]
    async fn refill_accepts_a_merged_recording_by_title_and_duration() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
        store_tracks(
            &storage,
            album_ids[0],
            &[(1, 1, "Speak to Me", REC_1), (1, 3, "Time", REC_3)],
        )
        .await;
        let provider = provider_with_recordings(
            ALBUM_RG,
            vec![
                TrackMetadata {
                    duration_ms: Some(202_500),
                    ..recorded(1, 1, "SPEAK TO ME", NEW_1)
                },
                recorded(1, 2, "On the Run", NEW_2),
                recorded(1, 3, "Time", REC_3),
            ],
        );

        refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

        assert_eq!(
            vec![
                slot(1, 1, "Speak to Me", Some(REC_1)),
                slot(1, 2, "On the Run", Some(NEW_2)),
                slot(1, 3, "Time", Some(REC_3)),
            ],
            tracklist(&storage, album_ids[0]).await,
            "a merged recording counts as agreement, the hole is filled and the stored \
             track is left as it is",
        );
    }

    // Extending an album past its highest stored track needs folder evidence
    // even when another album holds the recording: the provider's release can
    // be longer than the one the album's files came from.
    #[tokio::test]
    async fn refill_needs_folder_evidence_to_extend_an_album() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true), (ALBUM_RG_2, true)]).await;
        store_tracks(&storage, album_ids[0], &[(1, 1, "Breathe", REC_2)]).await;
        let intro = store_tracks(&storage, album_ids[1], &[(1, 1, "Speak to Me", REC_1)]).await[0];
        store_file(
            &storage,
            intro,
            "/music/Pink Floyd/Album B/01 Speak to Me.flac",
        )
        .await;
        let provider = FakeMusicMetadataProvider::new()
            .with_tracks(&mbid(ALBUM_RG), vec![recorded(1, 1, "Breathe", REC_2)])
            .with_tracks(
                &mbid(ALBUM_RG_2),
                vec![
                    recorded(1, 1, "Speak to Me", REC_1),
                    recorded(1, 2, "Breathe", REC_2),
                ],
            );

        refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;
        let second = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(20_000)).await;

        assert_eq!(
            (vec![slot(1, 1, "Speak to Me", Some(REC_1))], 0),
            (tracklist(&storage, album_ids[1]).await, second.considered),
            "a recording another album holds does not extend an album whose folder holds \
             no file of it; the album is stamped all the same",
        );
    }

    // Re-link guard: a surplus file whose name states another track number is
    // neither evidence for the slot nor taken over by it.
    #[tokio::test]
    async fn refill_neither_extends_nor_adopts_on_a_file_named_for_another_track() {
        const OWN_FILE: &str = "/music/Pink Floyd/Album A/01 Breathe.flac";
        const MISNAMED_FILE: &str =
            "/music/Pink Floyd/Album B/Pink Floyd - Album B - 05 - Breathe.flac";

        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true), (ALBUM_RG_2, true)]).await;
        let shared = store_tracks(&storage, album_ids[0], &[(1, 1, "Breathe", REC_2)]).await[0];
        store_file(&storage, shared, OWN_FILE).await;
        store_file(&storage, shared, MISNAMED_FILE).await;
        let intro = store_tracks(&storage, album_ids[1], &[(1, 1, "Speak to Me", REC_1)]).await[0];
        store_file(
            &storage,
            intro,
            "/music/Pink Floyd/Album B/01 Speak to Me.flac",
        )
        .await;
        let provider = FakeMusicMetadataProvider::new()
            .with_tracks(&mbid(ALBUM_RG), vec![recorded(1, 1, "Breathe", REC_2)])
            .with_tracks(
                &mbid(ALBUM_RG_2),
                vec![
                    recorded(1, 1, "Speak to Me", REC_1),
                    recorded(1, 2, "Breathe", REC_2),
                ],
            );

        let metrics = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

        assert_eq!(
            (
                vec![slot(1, 1, "Speak to Me", Some(REC_1))],
                vec![OWN_FILE.to_owned(), MISNAMED_FILE.to_owned()],
                0,
            ),
            (
                tracklist(&storage, album_ids[1]).await,
                file_paths(&storage, shared).await,
                metrics.relinked,
            ),
            "a file named for track 5 proves nothing about track 2: the album is not \
             extended and the file stays where it is",
        );
    }

    // Re-link guard: a folder where another album owns a file is no album's
    // exclusive home, so its surplus files prove nothing and move nowhere.
    #[tokio::test]
    async fn refill_ignores_surplus_files_in_a_folder_another_album_shares() {
        const OWN_FILE: &str = "/music/Pink Floyd/Album A/01 Breathe.flac";
        const SURPLUS_FILE: &str = "/music/Pink Floyd/Album B/02 Breathe.flac";
        const THIRD_RG: &str = "a1b2c3d4-0000-4000-8000-000000000003";

        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(
            &storage,
            &[(ALBUM_RG, true), (ALBUM_RG_2, true), (THIRD_RG, true)],
        )
        .await;
        let shared = store_tracks(&storage, album_ids[0], &[(1, 1, "Breathe", REC_2)]).await[0];
        store_file(&storage, shared, OWN_FILE).await;
        store_file(&storage, shared, SURPLUS_FILE).await;
        let intro = store_tracks(&storage, album_ids[1], &[(1, 1, "Speak to Me", REC_1)]).await[0];
        store_file(
            &storage,
            intro,
            "/music/Pink Floyd/Album B/01 Speak to Me.flac",
        )
        .await;
        let lodger = store_tracks(&storage, album_ids[2], &[(1, 1, "Money", REC_4)]).await[0];
        store_file(&storage, lodger, "/music/Pink Floyd/Album B/06 Money.flac").await;
        let provider = FakeMusicMetadataProvider::new()
            .with_tracks(&mbid(ALBUM_RG), vec![recorded(1, 1, "Breathe", REC_2)])
            .with_tracks(
                &mbid(ALBUM_RG_2),
                vec![
                    recorded(1, 1, "Speak to Me", REC_1),
                    recorded(1, 2, "Breathe", REC_2),
                ],
            )
            .with_tracks(&mbid(THIRD_RG), vec![recorded(1, 1, "Money", REC_4)]);

        refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

        assert_eq!(
            (
                vec![slot(1, 1, "Speak to Me", Some(REC_1))],
                vec![OWN_FILE.to_owned(), SURPLUS_FILE.to_owned()],
            ),
            (
                tracklist(&storage, album_ids[1]).await,
                file_paths(&storage, shared).await,
            ),
            "a surplus file in a folder two albums share neither extends the album nor moves",
        );
    }

    // The repeated-recording release: one recording on both discs, and the
    // files in the album's folder name the disc they belong to. A file
    // named for disc 1, or naming no disc, is refused for the disc-2 slot.
    #[tokio::test]
    async fn refill_refuses_a_repeated_recordings_file_named_for_the_other_disc() {
        const OWN_FILE: &str = "/music/Pink Floyd/Album A/03 Centuries.flac";

        let mut outcomes = Vec::new();
        for stray in [
            "/music/Pink Floyd/Album B/1-03 Centuries (copy).flac",
            "/music/Pink Floyd/Album B/03 Centuries.flac",
        ] {
            let TestStorage { storage, dir: _dir } = storage().await;
            let album_ids = seed_artist(&storage, &[(ALBUM_RG, true), (ALBUM_RG_2, true)]).await;
            let elsewhere =
                store_tracks(&storage, album_ids[0], &[(1, 1, "Centuries", REC_3)]).await[0];
            store_file(&storage, elsewhere, OWN_FILE).await;
            store_file(&storage, elsewhere, stray).await;
            store_repeated_recording_album::<0>(&storage, album_ids[1], None).await;
            let provider = FakeMusicMetadataProvider::new()
                .with_tracks(&mbid(ALBUM_RG), vec![recorded(1, 1, "Centuries", REC_3)])
                .with_tracks(&mbid(ALBUM_RG_2), repeated_recording_tracklist());

            let metrics =
                refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

            outcomes.push((
                slot_file_paths(&storage, album_ids[1], 2, 3).await,
                file_paths(&storage, elsewhere).await,
                metrics.relinked,
            ));
        }

        let kept = |stray: &str| (Vec::new(), vec![OWN_FILE.to_owned(), stray.to_owned()], 0);
        assert_eq!(
            vec![
                kept("/music/Pink Floyd/Album B/1-03 Centuries (copy).flac"),
                kept("/music/Pink Floyd/Album B/03 Centuries.flac"),
            ],
            outcomes,
            "the disc-2 hole is filled, but neither a file named for disc 1 nor one naming \
             no disc moves onto it",
        );
    }

    // The repeated-recording release with both files on the album's own disc-1
    // track: the disc-2 file leaves it for the disc-2 slot, and the disc-1 file
    // stays.
    #[tokio::test]
    async fn refill_moves_a_repeated_recordings_file_to_the_disc_its_name_states() {
        const DISC_TWO_FILE: &str = "/music/Pink Floyd/Album B/2-03 Centuries.flac";
        const DISC_ONE_FILE: &str = "/music/Pink Floyd/Album B/1-03 Centuries.flac";

        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
        store_repeated_recording_album(
            &storage,
            album_ids[0],
            Some([DISC_TWO_FILE, DISC_ONE_FILE]),
        )
        .await;
        let provider = provider_with_recordings(ALBUM_RG, repeated_recording_tracklist());

        let metrics = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

        assert_eq!(
            (
                vec![DISC_ONE_FILE.to_owned()],
                vec![DISC_TWO_FILE.to_owned()],
                1,
            ),
            (
                slot_file_paths(&storage, album_ids[0], 1, 3).await,
                slot_file_paths(&storage, album_ids[0], 2, 3).await,
                metrics.relinked,
            ),
            "the file named 2-03 moves to disc 2 while its track keeps the file named 1-03",
        );
    }

    // Re-link guard: a file whose name states no slot cannot name the missing
    // one, so an internal hole is filled without it.
    #[tokio::test]
    async fn refill_does_not_adopt_a_file_whose_name_states_no_slot() {
        const OWN_FILE: &str = "/music/Pink Floyd/Album A/01 Breathe.flac";
        const UNNUMBERED_FILE: &str = "/music/Pink Floyd/Album B/Breathe.flac";

        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true), (ALBUM_RG_2, true)]).await;
        let shared = store_tracks(&storage, album_ids[0], &[(1, 1, "Breathe", REC_2)]).await[0];
        store_file(&storage, shared, OWN_FILE).await;
        store_file(&storage, shared, UNNUMBERED_FILE).await;
        let tracks = store_tracks(
            &storage,
            album_ids[1],
            &[(1, 1, "Speak to Me", REC_1), (1, 3, "Time", REC_3)],
        )
        .await;
        for (track_id, path) in tracks.iter().zip([
            "/music/Pink Floyd/Album B/01 Speak to Me.flac",
            "/music/Pink Floyd/Album B/03 Time.flac",
        ]) {
            store_file(&storage, *track_id, path).await;
        }
        let provider = FakeMusicMetadataProvider::new()
            .with_tracks(&mbid(ALBUM_RG), vec![recorded(1, 1, "Breathe", REC_2)])
            .with_tracks(
                &mbid(ALBUM_RG_2),
                vec![
                    recorded(1, 1, "Speak to Me", REC_1),
                    recorded(1, 2, "Breathe", REC_2),
                    recorded(1, 3, "Time", REC_3),
                ],
            );

        refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

        assert_eq!(
            (
                Vec::<String>::new(),
                vec![OWN_FILE.to_owned(), UNNUMBERED_FILE.to_owned()],
            ),
            (
                slot_file_paths(&storage, album_ids[1], 1, 2).await,
                file_paths(&storage, shared).await,
            ),
            "the hole is filled but a file naming no track number stays where it is",
        );
    }

    // A file naming the missing slot is not taken from one of the album's own
    // tracks that has no other file: that track would be left empty.
    #[tokio::test]
    async fn refill_never_takes_the_only_file_of_the_albums_own_track() {
        const MISFILED: &str = "/music/Pink Floyd/Album B/2-03 Centuries.flac";

        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
        store_repeated_recording_album(&storage, album_ids[0], Some([MISFILED])).await;
        let provider = provider_with_recordings(ALBUM_RG, repeated_recording_tracklist());

        let metrics = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

        assert_eq!(
            (vec![MISFILED.to_owned()], Vec::<String>::new(), 0),
            (
                slot_file_paths(&storage, album_ids[0], 1, 3).await,
                slot_file_paths(&storage, album_ids[0], 2, 3).await,
                metrics.relinked,
            ),
            "the disc-1 track keeps its only file even though the file names disc 2",
        );
    }

    // A multi-disc album that lists the recording once: the disc is implied, so
    // a file naming only the track number is taken over.
    #[tokio::test]
    async fn refill_adopts_by_track_number_when_a_multi_disc_album_lists_the_recording_once() {
        const OWN_FILE: &str = "/music/Pink Floyd/Album A/01 Breathe.flac";
        const SURPLUS_FILE: &str =
            "/music/Pink Floyd/Album B/Pink Floyd - Album B - 02 - Breathe.flac";

        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true), (ALBUM_RG_2, true)]).await;
        let shared = store_tracks(&storage, album_ids[0], &[(1, 1, "Breathe", REC_2)]).await[0];
        store_file(&storage, shared, OWN_FILE).await;
        store_file(&storage, shared, SURPLUS_FILE).await;
        let tracks = store_tracks(
            &storage,
            album_ids[1],
            &[
                (1, 1, "Speak to Me", REC_1),
                (2, 1, "Time", REC_3),
                (2, 3, "Money", REC_4),
            ],
        )
        .await;
        for (track_id, path) in tracks.iter().zip([
            "/music/Pink Floyd/Album B/1-01 Speak to Me.flac",
            "/music/Pink Floyd/Album B/2-01 Time.flac",
            "/music/Pink Floyd/Album B/2-03 Money.flac",
        ]) {
            store_file(&storage, *track_id, path).await;
        }
        let provider = FakeMusicMetadataProvider::new()
            .with_tracks(&mbid(ALBUM_RG), vec![recorded(1, 1, "Breathe", REC_2)])
            .with_tracks(
                &mbid(ALBUM_RG_2),
                vec![
                    recorded(1, 1, "Speak to Me", REC_1),
                    recorded(2, 1, "Time", REC_3),
                    recorded(2, 2, "Breathe", REC_2),
                    recorded(2, 3, "Money", REC_4),
                ],
            );

        refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

        assert_eq!(
            vec![SURPLUS_FILE.to_owned()],
            slot_file_paths(&storage, album_ids[1], 2, 2).await,
            "the only disc listing the recording is the file's disc",
        );
    }

    // Repair of a foreign own file: this album's file is recorded as the only
    // file of another album's track. The file sits in this album's folder and
    // names the missing slot, and the other album's own home folder is
    // elsewhere, so the new track takes it and the other album's track is left
    // without a file — honestly wanted.
    #[tokio::test]
    async fn refill_takes_back_the_only_file_another_albums_track_borrowed() {
        const BORROWED_FILE: &str = "/music/Pink Floyd/Album B/02 Breathe.flac";

        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true), (ALBUM_RG_2, true)]).await;
        let borrower_tracks = store_tracks(
            &storage,
            album_ids[0],
            &[
                (1, 1, "Breathe", REC_2),
                (1, 2, "Us and Them", NEW_1),
                (1, 3, "Any Colour You Like", NEW_2),
            ],
        )
        .await;
        for (track_id, path) in borrower_tracks.iter().zip([
            BORROWED_FILE,
            "/music/Pink Floyd/Album A/02 Us and Them.flac",
            "/music/Pink Floyd/Album A/03 Any Colour You Like.flac",
        ]) {
            store_file(&storage, *track_id, path).await;
        }
        let intro = store_tracks(&storage, album_ids[1], &[(1, 1, "Speak to Me", REC_1)]).await[0];
        store_file(
            &storage,
            intro,
            "/music/Pink Floyd/Album B/01 Speak to Me.flac",
        )
        .await;
        let provider = FakeMusicMetadataProvider::new()
            .with_tracks(
                &mbid(ALBUM_RG),
                vec![
                    recorded(1, 1, "Breathe", REC_2),
                    recorded(1, 2, "Us and Them", NEW_1),
                    recorded(1, 3, "Any Colour You Like", NEW_2),
                ],
            )
            .with_tracks(
                &mbid(ALBUM_RG_2),
                vec![
                    recorded(1, 1, "Speak to Me", REC_1),
                    recorded(1, 2, "Breathe", REC_2),
                ],
            );

        let metrics = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

        assert_eq!(
            (vec![BORROWED_FILE.to_owned()], Vec::<String>::new(), 1),
            (
                slot_file_paths(&storage, album_ids[1], 1, 2).await,
                file_paths(&storage, borrower_tracks[0]).await,
                metrics.relinked,
            ),
            "the borrowed file returns to its album's new slot and the borrowing track is \
             left without a file",
        );
    }

    // This album's file is recorded on another album's track, and that file is
    // the other album's only one: its claim to this folder rests on the very file
    // being moved, so the file comes home and the other album's track is left
    // without a file.
    #[tokio::test]
    async fn refill_takes_back_a_borrowed_file_that_is_its_albums_only_file() {
        const BORROWED_FILE: &str = "/music/Pink Floyd/Album B/02 Breathe.flac";

        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true), (ALBUM_RG_2, true)]).await;
        let borrower_tracks = store_tracks(
            &storage,
            album_ids[0],
            &[
                (1, 1, "Breathe", REC_2),
                (1, 2, "Us and Them", NEW_1),
                (1, 3, "Any Colour You Like", NEW_2),
            ],
        )
        .await;
        store_file(&storage, borrower_tracks[0], BORROWED_FILE).await;
        let intro = store_tracks(&storage, album_ids[1], &[(1, 1, "Speak to Me", REC_1)]).await[0];
        store_file(
            &storage,
            intro,
            "/music/Pink Floyd/Album B/01 Speak to Me.flac",
        )
        .await;
        let provider = FakeMusicMetadataProvider::new()
            .with_tracks(
                &mbid(ALBUM_RG),
                vec![
                    recorded(1, 1, "Breathe", REC_2),
                    recorded(1, 2, "Us and Them", NEW_1),
                    recorded(1, 3, "Any Colour You Like", NEW_2),
                ],
            )
            .with_tracks(
                &mbid(ALBUM_RG_2),
                vec![
                    recorded(1, 1, "Speak to Me", REC_1),
                    recorded(1, 2, "Breathe", REC_2),
                ],
            );

        let metrics = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

        assert_eq!(
            (vec![BORROWED_FILE.to_owned()], Vec::<String>::new(), 1),
            (
                slot_file_paths(&storage, album_ids[1], 1, 2).await,
                file_paths(&storage, borrower_tracks[0]).await,
                metrics.relinked,
            ),
            "the other album's only file returns to this album's new slot and its track is \
             left without a file",
        );
    }

    // Every own file another album keeps in this folder names a slot this album
    // is missing, so the plan moves them all: the other album's claim to the
    // folder rests only on the files moved out of it. Each file comes home — the
    // hole's and the extension's — and the other album's tracks are left
    // without files.
    #[tokio::test]
    async fn refill_takes_back_every_file_when_their_album_keeps_nothing_else_there() {
        const BORROWED_BREATHE: &str = "/music/Pink Floyd/Album B/02 Breathe.flac";
        const BORROWED_MONEY: &str = "/music/Pink Floyd/Album B/04 Money.flac";

        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true), (ALBUM_RG_2, true)]).await;
        let borrower_tracks =
            store_ep_holding(&storage, album_ids[0], [BORROWED_BREATHE, BORROWED_MONEY]).await;
        store_album_missing_breathe_and_money(&storage, album_ids[1]).await;

        let metrics = refresh_once(
            &storage,
            &ep_and_album_provider(),
            &NoopLibraryPublisher,
            at(10_000),
        )
        .await;

        assert_eq!(
            (
                vec![BORROWED_BREATHE.to_owned()],
                vec![BORROWED_MONEY.to_owned()],
                (Vec::<String>::new(), Vec::<String>::new()),
                2,
            ),
            (
                slot_file_paths(&storage, album_ids[1], 1, 2).await,
                slot_file_paths(&storage, album_ids[1], 1, 4).await,
                (
                    file_paths(&storage, borrower_tracks[0]).await,
                    file_paths(&storage, borrower_tracks[1]).await,
                ),
                metrics.relinked,
            ),
            "both files come home and the EP is left without files",
        );
    }

    // An EP that keeps another own file in this album's folder — one no slot
    // of this album takes — is at home there in its own right, so the folder
    // is genuinely shared: none of the EP's files is taken, nor counted as
    // evidence. The hole is filled without a file.
    #[tokio::test]
    async fn refill_never_takes_a_file_from_an_album_that_keeps_another_file_there() {
        const EP_BREATHE: &str = "/music/Pink Floyd/Album B/02 Breathe.flac";
        const EP_MONEY: &str = "/music/Pink Floyd/Album B/Money.flac";

        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true), (ALBUM_RG_2, true)]).await;
        let ep_tracks = store_ep_holding(&storage, album_ids[0], [EP_BREATHE, EP_MONEY]).await;
        store_album_missing_breathe_and_money(&storage, album_ids[1]).await;

        let metrics = refresh_once(
            &storage,
            &ep_and_album_provider(),
            &NoopLibraryPublisher,
            at(10_000),
        )
        .await;

        assert_eq!(
            (
                vec![
                    slot(1, 1, "Speak to Me", Some(REC_1)),
                    slot(1, 2, "Breathe", Some(REC_2)),
                    slot(1, 3, "Time", Some(REC_3)),
                ],
                Vec::<String>::new(),
                (vec![EP_BREATHE.to_owned()], vec![EP_MONEY.to_owned()]),
                0,
            ),
            (
                tracklist(&storage, album_ids[1]).await,
                slot_file_paths(&storage, album_ids[1], 1, 2).await,
                (
                    file_paths(&storage, ep_tracks[0]).await,
                    file_paths(&storage, ep_tracks[1]).await,
                ),
                metrics.relinked,
            ),
            "the EP keeps both files; the album's hole is filled without one and its slot \
             past the highest track is left out",
        );
    }

    // Every file naming the slot counts, even one the album may not take: here
    // the album's own disc-1 track's only file and another album's file both
    // name disc 2 track 3. Which belongs there is ambiguous, so the slot is
    // filled and neither file moves.
    #[tokio::test]
    async fn refill_adopts_nothing_when_a_file_it_may_not_take_also_names_the_slot() {
        const OWN_ONLY_FILE: &str = "/music/Pink Floyd/Album B/2-03 Centuries.flac";
        const OTHER_ALBUMS_FILE: &str = "/music/Pink Floyd/Album B/2-03 Centuries (Album A).flac";
        const OTHER_REC: &str = "33333333-3333-4333-8333-000000000001";

        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true), (ALBUM_RG_2, true)]).await;
        let other_tracks = store_tracks(
            &storage,
            album_ids[0],
            &[
                (1, 1, "Centuries", REC_3),
                (1, 2, "Intro", NEW_3),
                (1, 3, "Outro", OTHER_REC),
            ],
        )
        .await;
        for (track_id, path) in other_tracks.iter().zip([
            OTHER_ALBUMS_FILE,
            "/music/Pink Floyd/Album A/02 Intro.flac",
            "/music/Pink Floyd/Album A/03 Outro.flac",
        ]) {
            store_file(&storage, *track_id, path).await;
        }
        store_repeated_recording_album(&storage, album_ids[1], Some([OWN_ONLY_FILE])).await;
        let provider = FakeMusicMetadataProvider::new()
            .with_tracks(
                &mbid(ALBUM_RG),
                vec![
                    recorded(1, 1, "Centuries", REC_3),
                    recorded(1, 2, "Intro", NEW_3),
                    recorded(1, 3, "Outro", OTHER_REC),
                ],
            )
            .with_tracks(&mbid(ALBUM_RG_2), repeated_recording_tracklist());

        let metrics = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

        assert_eq!(
            (
                Vec::<String>::new(),
                vec![OWN_ONLY_FILE.to_owned()],
                vec![OTHER_ALBUMS_FILE.to_owned()],
                0,
            ),
            (
                slot_file_paths(&storage, album_ids[1], 2, 3).await,
                slot_file_paths(&storage, album_ids[1], 1, 3).await,
                file_paths(&storage, other_tracks[0]).await,
                metrics.relinked,
            ),
            "two files name the slot, so it is filled without either",
        );
    }

    #[tokio::test]
    async fn an_album_holding_tracks_whose_release_group_is_gone_is_never_fetched_again() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
        store_tracks(&storage, album_ids[0], &[(1, 1, "Speak to Me", REC_1)]).await;
        let provider = gone_provider();

        let first = refresh_once(&storage, &provider, &NoopLibraryPublisher, MISSED_AT).await;
        let next_tick = refresh_once(&storage, &provider, &NoopLibraryPublisher, NEXT_TICK).await;
        let next_week = refresh_once(&storage, &provider, &NoopLibraryPublisher, NEXT_WEEK).await;

        assert_eq!(
            ((1, 0), 0, (1, 0)),
            (
                (first.not_found, first.errored),
                next_tick.considered,
                (next_week.discographies_checked, next_week.considered),
            ),
            "the album is stamped for good, whatever its artist's weekly re-check",
        );
    }

    #[tokio::test]
    async fn a_track_less_album_that_is_not_found_is_not_fetched_on_the_next_tick() {
        const LOST_RG: &str = "5f0c1b7e-9d34-4a52-8e61-0d2f6b9a1435";
        let capture = crate::acquire::shared::test::capture();
        let TestStorage { storage, dir: _dir } = storage().await;
        seed_artist(&storage, &[(LOST_RG, true)]).await;
        let provider = gone_provider();

        let first = refresh_once(&storage, &provider, &NoopLibraryPublisher, MISSED_AT).await;
        let next_tick = refresh_once(&storage, &provider, &NoopLibraryPublisher, NEXT_TICK).await;

        let log = capture.text();
        let levels: Vec<&str> = log
            .lines()
            .filter(|line| line.contains(LOST_RG))
            .filter_map(|line| {
                ["WARN", "INFO"]
                    .into_iter()
                    .find(|level| line.contains(level))
            })
            .collect();
        assert_eq!(
            ((1, 0), 0, 1, vec!["INFO"]),
            (
                (first.not_found, first.errored),
                next_tick.considered,
                provider.calls(MusicCall::AlbumTracks),
                levels,
            ),
            "one fetch, counted as not found and logged once",
        );
    }

    #[tokio::test]
    async fn a_track_less_album_that_was_not_found_fills_after_the_weekly_recheck() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
        let provider = provider_with_album_tracks(
            ALBUM_RG,
            vec![track(1, 1, "Pigs on the Wing 1"), track(1, 2, "Dogs")],
        )
        .failing_first(MusicCall::AlbumTracks, FakeFailure::NotFound, 1);

        refresh_once(&storage, &provider, &NoopLibraryPublisher, MISSED_AT).await;
        let next_tick = refresh_once(&storage, &provider, &NoopLibraryPublisher, NEXT_TICK).await;
        refresh_once(&storage, &provider, &NoopLibraryPublisher, NEXT_WEEK).await;

        assert_eq!(
            (
                0,
                vec![
                    slot(1, 1, "Pigs on the Wing 1", None),
                    slot(1, 2, "Dogs", None),
                ],
            ),
            (
                next_tick.considered,
                tracklist(&storage, album_ids[0]).await
            ),
            "the album waits for its artist's re-check, then fills from the restored entry",
        );
    }

    #[tokio::test]
    async fn an_artist_over_the_release_group_limit_gets_its_lost_album_tried_once_a_week() {
        let TestStorage { storage, dir: _dir } = storage().await;
        seed_artist(&storage, &[(ALBUM_RG, true)]).await;
        let provider = gone_provider().failing(
            MusicCall::ArtistReleaseGroups,
            FakeFailure::TooManyReleaseGroups {
                listed: 1_500,
                limit: 1_000,
            },
        );

        let first = refresh_once(&storage, &provider, &NoopLibraryPublisher, MISSED_AT).await;
        let next_tick = refresh_once(&storage, &provider, &NoopLibraryPublisher, NEXT_TICK).await;
        let next_week = refresh_once(&storage, &provider, &NoopLibraryPublisher, NEXT_WEEK).await;

        assert_eq!(
            [1, 0, 1],
            [first, next_tick, next_week].map(|tick| tick.not_found),
            "the refused re-check is still the album's weekly turn",
        );
    }

    #[tokio::test]
    async fn a_track_less_album_the_provider_could_not_answer_for_is_fetched_on_the_next_tick() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
        let provider = provider_with_album_tracks(ALBUM_RG, vec![track(1, 1, "Dogs")])
            .failing_first(
                MusicCall::AlbumTracks,
                FakeFailure::Unreachable("bad gateway".to_owned()),
                1,
            );

        let failed = refresh_once(&storage, &provider, &NoopLibraryPublisher, MISSED_AT).await;
        refresh_once(&storage, &provider, &NoopLibraryPublisher, NEXT_TICK).await;

        assert_eq!(
            ((0, 1), vec![slot(1, 1, "Dogs", None)]),
            (
                (failed.not_found, failed.errored),
                tracklist(&storage, album_ids[0]).await,
            ),
            "a transport error leaves the album for the next tick, which fills it",
        );
    }

    // The library scan's on-demand population stamps the album it fills, so the
    // background tick does not fetch it again.
    #[tokio::test]
    async fn ensure_album_tracks_populates_a_track_less_album_and_stamps_it() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
        let provider = provider_with_album_tracks(
            ALBUM_RG,
            vec![track(1, 1, "Pigs on the Wing 1"), track(1, 2, "Dogs")],
        );
        let album = storage
            .albums()
            .by_id(album_ids[0])
            .await
            .expect("album lookup")
            .expect("the album");

        let filled = super::ensure_album_tracks(&storage, &provider, &album, &mbid(ALBUM_RG), &[])
            .await
            .expect("the album's tracks are read and written");
        let tick = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

        assert_eq!(
            (
                Ok(super::Tracklist::Held),
                vec![
                    slot(1, 1, "Pigs on the Wing 1", None),
                    slot(1, 2, "Dogs", None),
                ],
                0,
            ),
            (
                filled,
                tracklist(&storage, album_ids[0]).await,
                tick.considered
            ),
            "the scan populates the album and stamps it out of the refresh candidates",
        );
    }

    // A track refresh that fills the album while a scan adoption lists its
    // editions wins: the adoption writes nothing over it and stamps nothing.
    #[tokio::test]
    async fn an_adoption_leaves_an_album_the_refresh_filled_meanwhile_as_it_is() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
        let album = storage
            .albums()
            .by_id(album_ids[0])
            .await
            .expect("album lookup")
            .expect("the album");
        let provider = filling_mid_adoption(
            provider_with_album_tracks(
                ALBUM_RG,
                vec![track(1, 1, "Pigs on the Wing 1"), track(1, 2, "Dogs")],
            ),
            &storage,
            album_ids[0],
        );

        let filled = super::ensure_album_tracks(&storage, &provider, &album, &mbid(ALBUM_RG), &[])
            .await
            .expect("the album's tracks are read and written");
        let candidates: Vec<i64> = storage
            .albums()
            .track_refresh_candidates(album.artist_id)
            .await
            .expect("the refresh candidates read")
            .iter()
            .map(|candidate| candidate.id)
            .collect();

        assert_eq!(
            (
                Ok(super::Tracklist::Held),
                vec![slot(1, 1, "Sheep", None)],
                vec![album_ids[0]],
            ),
            (filled, tracklist(&storage, album_ids[0]).await, candidates),
            "the refresh's track stays the album's only one and the album stays unstamped",
        );
    }

    #[tokio::test]
    async fn a_refresh_reads_an_album_from_the_release_the_scan_filled_it_from() {
        const RELEASE: &str = "24036e7c-ef22-40db-a688-d30f2b9f4b44";
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
        let listed = |number: u16, recording: &str, title: &str| TrackMetadata {
            mb_id: Some(mbid(recording)),
            ..track(1, number, title)
        };
        let release_tracks = vec![
            listed(1, REC_1, "Devil"),
            listed(2, REC_2, "Showdown"),
            listed(3, REC_3, "Free Yourself"),
        ];
        let provider = FakeMusicMetadataProvider::new()
            .with_tracks(&mbid(ALBUM_RG), vec![listed(1, REC_1, "Devil")])
            .with_tracks(&mbid(RELEASE), release_tracks.clone());
        let stored: Vec<EditionTrack> = [&release_tracks[0], &release_tracks[2]]
            .into_iter()
            .map(|entry| EditionTrack {
                mb_id: entry.mb_id.clone(),
                disc_number: entry.disc_number,
                track_number: entry.track_number,
                title: entry.title.clone(),
                duration_ms: entry.duration_ms,
                optional: false,
            })
            .collect();
        storage
            .tracks()
            .populate_edition(
                album_ids[0],
                &AlbumEdition::Release(mbid(RELEASE)),
                &stored,
                at(5_000),
            )
            .await
            .expect("the scan fills the album from the release");
        clear_tracks_refreshed(&storage, album_ids[0]).await;

        refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

        assert_eq!(
            vec![
                slot(1, 1, "Devil", Some(REC_1)),
                slot(1, 2, "Showdown", Some(REC_2)),
                slot(1, 3, "Free Yourself", Some(REC_3)),
            ],
            tracklist(&storage, album_ids[0]).await,
            "a refresh of the scan-filled album reads its own release and fills the hole at 2, \
             which the standard edition does not list",
        );
    }

    // Enrichment success: a never-checked artist with a Wikidata QID gets its
    // image/bio persisted and its metadata_checked_at stamped, so it clears the
    // candidate gate.
    #[tokio::test]
    async fn enrich_once_persists_and_stamps_a_candidate() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = seed_one_artist(&storage).await;
        let provider = provider_with_qid(Some(ENRICH_QID));
        let enrichment = enrichment_fake(EnrichOutcome::Data(full_enrichment()));
        let library = RecordingLibrary::default();

        let metrics = enrich_once(&storage, &provider, &enrichment, &library, at(9_000)).await;

        assert_eq!(
            vec![LibraryChange::new(
                MediaType::Music,
                LibraryChangeAction::Changed,
                id
            )],
            library.told(),
            "the artist's open page is told",
        );
        assert_eq!(1, metrics.enriched, "the candidate resolved image/bio");
        assert_eq!(0, metrics.absent);
        assert_eq!(0, metrics.enrich_errored);

        let artist = storage
            .artists()
            .by_id(id)
            .await
            .expect("query")
            .expect("artist");
        assert_eq!(full_enrichment().image_url, artist.image_url);
        assert_eq!(full_enrichment().bio, artist.bio);
        assert_eq!(full_enrichment().bio_source_url, artist.bio_source_url);

        let still_candidate = storage
            .artists()
            .list_needing_enrichment()
            .await
            .expect("candidates")
            .into_iter()
            .any(|candidate| candidate.id == id);
        assert!(
            !still_candidate,
            "a stamped artist is no longer a candidate"
        );
    }

    // Enrichment absence: a completed lookup with no data still stamps, so the
    // artist is not retried forever, and its columns stay NULL.
    #[tokio::test]
    async fn enrich_once_absence_stamps_without_data() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = seed_one_artist(&storage).await;
        let provider = provider_with_qid(Some(ENRICH_QID));
        let enrichment = enrichment_fake(EnrichOutcome::Absent);

        let metrics = enrich_once(
            &storage,
            &provider,
            &enrichment,
            &NoopLibraryPublisher,
            at(9_000),
        )
        .await;

        assert_eq!(1, metrics.absent, "the lookup completed with no data");
        assert_eq!(0, metrics.enriched);
        assert_eq!(0, metrics.enrich_errored);

        let artist = storage
            .artists()
            .by_id(id)
            .await
            .expect("query")
            .expect("artist");
        assert_eq!(None, artist.image_url);
        assert_eq!(None, artist.bio);
        let still_candidate = storage
            .artists()
            .list_needing_enrichment()
            .await
            .expect("candidates")
            .into_iter()
            .any(|candidate| candidate.id == id);
        assert!(!still_candidate, "an absence stamp clears the gate too");
    }

    // Enrichment transport error: nothing is stamped, so the artist stays a
    // candidate and is retried a later tick.
    #[tokio::test]
    async fn enrich_once_transport_error_leaves_candidate() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = seed_one_artist(&storage).await;
        let provider = provider_with_qid(Some(ENRICH_QID));
        let enrichment = enrichment_fake(EnrichOutcome::Transport);

        let metrics = enrich_once(
            &storage,
            &provider,
            &enrichment,
            &NoopLibraryPublisher,
            at(9_000),
        )
        .await;

        assert_eq!(1, metrics.enrich_errored, "a transport error is counted");
        assert_eq!(0, metrics.enriched);
        assert_eq!(0, metrics.absent);

        let artist = storage
            .artists()
            .by_id(id)
            .await
            .expect("query")
            .expect("artist");
        assert_eq!(
            None, artist.image_url,
            "nothing persisted on transport error"
        );
        let still_candidate = storage
            .artists()
            .list_needing_enrichment()
            .await
            .expect("candidates")
            .into_iter()
            .any(|candidate| candidate.id == id);
        assert!(
            still_candidate,
            "a transport error leaves the artist a candidate"
        );
    }

    // An artist with no Wikidata relation resolves to absence (stamped), never an
    // error — the enrichment source is never even called.
    #[tokio::test]
    async fn enrich_once_no_qid_is_absence() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = seed_one_artist(&storage).await;
        let provider = provider_with_qid(None);
        let enrichment = enrichment_fake(EnrichOutcome::Transport);

        let metrics = enrich_once(
            &storage,
            &provider,
            &enrichment,
            &NoopLibraryPublisher,
            at(9_000),
        )
        .await;

        assert_eq!(1, metrics.absent, "no Wikidata relation is an absence");
        assert_eq!(0, metrics.enrich_errored);
        let still_candidate = storage
            .artists()
            .list_needing_enrichment()
            .await
            .expect("candidates")
            .into_iter()
            .any(|candidate| candidate.id == id);
        assert!(!still_candidate, "the absence stamp clears the gate");
    }

    // Skip-when-stamped: a pre-stamped artist is not a candidate, so a second
    // enrichment pass never re-processes it — only the unstamped peer is.
    #[tokio::test]
    async fn enrich_once_skips_already_stamped() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id = seed_one_artist(&storage).await;
        // Pre-stamp the artist (as a prior successful pass would).
        storage
            .artists()
            .record_enrichment(id, &StoredEnrichment::default(), at(1_000))
            .await
            .expect("pre-stamp");
        let provider = provider_with_qid(Some(ENRICH_QID));
        let enrichment = enrichment_fake(EnrichOutcome::Data(full_enrichment()));

        let metrics = enrich_once(
            &storage,
            &provider,
            &enrichment,
            &NoopLibraryPublisher,
            at(9_000),
        )
        .await;

        assert_eq!(0, metrics.enriched, "the stamped artist is not reprocessed");
        assert_eq!(0, metrics.absent);
        assert_eq!(0, metrics.enrich_errored);
        let artist = storage
            .artists()
            .by_id(id)
            .await
            .expect("query")
            .expect("artist");
        assert_eq!(None, artist.image_url, "the stamped artist keeps its NULLs");
    }

    // The emitted tick metrics aggregate across every candidate in the pass —
    // the counts the INFO progress/summary lines report are the sum over the
    // whole sweep, not a single artist. Pins that a multi-artist tick surfaces
    // the true totals an operator watches.
    #[tokio::test]
    async fn enrich_once_aggregates_counts_across_candidates() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let mbids = [
            "83d91898-7763-47d7-b03b-b92132375c47",
            "a74b1b7f-71a5-4011-9441-d0b5e4122711",
            "b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d",
        ];
        seed_candidates(&storage, &mbids).await;
        let provider = provider_with_qids(&mbids, ENRICH_QID);
        let enrichment = enrichment_fake(EnrichOutcome::Data(full_enrichment()));

        let metrics = enrich_once(
            &storage,
            &provider,
            &enrichment,
            &NoopLibraryPublisher,
            at(9_000),
        )
        .await;

        assert_eq!(
            3, metrics.enriched,
            "all three candidates aggregate into the emitted enriched count",
        );
        assert_eq!(0, metrics.absent);
        assert_eq!(0, metrics.enrich_errored);
        assert_eq!(
            0,
            storage
                .artists()
                .list_needing_enrichment()
                .await
                .expect("candidates")
                .len(),
            "every candidate was stamped, clearing the gate",
        );
    }

    fn repeated_recording_tracklist() -> Vec<TrackMetadata> {
        vec![
            recorded(1, 1, "Sun Stars", REC_1),
            recorded(1, 2, "Object", REC_2),
            recorded(1, 3, "Centuries", REC_3),
            recorded(2, 1, "Sun Stars (Unmixed)", REC_4),
            recorded(2, 2, "Object (Unmixed)", NEW_1),
            recorded(2, 3, "Centuries", REC_3),
            recorded(2, 4, "Algebra (Unmixed)", NEW_2),
        ]
    }

    async fn store_repeated_recording_album<const FILES: usize>(
        storage: &Storage,
        album_id: i64,
        centuries_files: Option<[&str; FILES]>,
    ) {
        let tracks = store_tracks(
            storage,
            album_id,
            &[
                (1, 1, "Sun Stars", REC_1),
                (1, 2, "Object", REC_2),
                (1, 3, "Centuries", REC_3),
                (2, 1, "Sun Stars (Unmixed)", REC_4),
                (2, 2, "Object (Unmixed)", NEW_1),
                (2, 4, "Algebra (Unmixed)", NEW_2),
            ],
        )
        .await;
        for (track_id, name) in tracks.iter().zip([
            "1-01 Sun Stars.flac",
            "1-02 Object.flac",
            "1-03 Centuries.flac",
            "2-01 Sun Stars.flac",
            "2-02 Object.flac",
            "2-04 Algebra.flac",
        ]) {
            match (name.starts_with("1-03"), centuries_files) {
                (true, Some(files)) => {
                    for path in files {
                        store_file(storage, *track_id, path).await;
                    }
                }
                _ => {
                    store_file(
                        storage,
                        *track_id,
                        &format!("/music/Pink Floyd/Album B/{name}"),
                    )
                    .await;
                }
            }
        }
    }

    async fn store_ep_holding(storage: &Storage, album_id: i64, paths: [&str; 2]) -> Vec<i64> {
        let tracks = store_tracks(
            storage,
            album_id,
            &[(1, 1, "Breathe", REC_2), (1, 2, "Money", REC_4)],
        )
        .await;
        for (track_id, path) in tracks.iter().zip(paths) {
            store_file(storage, *track_id, path).await;
        }
        tracks
    }

    // Breathe is a hole below Time, Money a slot past it.
    async fn store_album_missing_breathe_and_money(storage: &Storage, album_id: i64) {
        let tracks = store_tracks(
            storage,
            album_id,
            &[(1, 1, "Speak to Me", REC_1), (1, 3, "Time", REC_3)],
        )
        .await;
        for (track_id, path) in tracks.iter().zip([
            "/music/Pink Floyd/Album B/01 Speak to Me.flac",
            "/music/Pink Floyd/Album B/03 Time.flac",
        ]) {
            store_file(storage, *track_id, path).await;
        }
    }

    fn ep_and_album_provider() -> FakeMusicMetadataProvider {
        FakeMusicMetadataProvider::new()
            .with_tracks(
                &mbid(ALBUM_RG),
                vec![
                    recorded(1, 1, "Breathe", REC_2),
                    recorded(1, 2, "Money", REC_4),
                ],
            )
            .with_tracks(
                &mbid(ALBUM_RG_2),
                vec![
                    recorded(1, 1, "Speak to Me", REC_1),
                    recorded(1, 2, "Breathe", REC_2),
                    recorded(1, 3, "Time", REC_3),
                    recorded(1, 4, "Money", REC_4),
                ],
            )
    }

    async fn edition_marks(storage: &Storage, album_id: i64) -> Vec<(u16, u16, EditionExtra)> {
        let marks = storage
            .tracks()
            .edition_extras(album_id)
            .await
            .expect("edition marks");
        storage
            .tracks()
            .by_album(album_id)
            .await
            .expect("album tracks")
            .into_iter()
            .filter_map(|track| {
                marks
                    .get(&track.id)
                    .map(|mark| (track.disc_number, track.track_number, *mark))
            })
            .collect()
    }

    // A legacy superset album the refresh stamped long ago: `1-1` and `1-4` filed, `1-2`, `1-3` and `1-5` file-less.
    async fn seed_legacy_superset(storage: &Storage) -> (i64, Vec<i64>, FakeMusicMetadataProvider) {
        let album_ids = seed_artist(storage, &[(ALBUM_RG, true)]).await;
        let ids = store_tracks(
            storage,
            album_ids[0],
            &[
                (1, 1, "Speak to Me", REC_1),
                (1, 2, "Breathe", REC_2),
                (1, 3, "Breathe (Bonus Remix)", REC_3),
                (1, 4, "Demo", REC_4),
                (1, 5, "Time", NEW_3),
            ],
        )
        .await;
        store_file(storage, ids[0], "/music/Pink Floyd/Album/01.flac").await;
        store_file(storage, ids[3], "/music/Pink Floyd/Album/04.flac").await;
        storage
            .albums()
            .mark_tracks_refreshed(album_ids[0], at(0))
            .await
            .expect("legacy stamp");
        let provider = provider_with_recordings(
            ALBUM_RG,
            vec![
                recorded(1, 1, "Speak to Me", REC_1),
                recorded(1, 2, "Breathe", REC_2),
                recorded(1, 3, "Time", NEW_1),
                recorded(1, 4, "Money", NEW_2),
            ],
        );
        (album_ids[0], ids, provider)
    }

    // The operator's decision on legacy superset tracklists: a file-less track
    // on no position of the standard edition becomes optional. A filed one, one
    // whose title the edition lists under another recording, and the edition's
    // own tracks are left alone; nothing is added, moved or deleted.
    #[tokio::test]
    async fn a_refreshed_albums_file_less_extras_become_optional_and_nothing_else_changes() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (album_id, _, provider) = seed_legacy_superset(&storage).await;
        let before = tracklist(&storage, album_id).await;

        let library = RecordingLibrary::default();
        let first = refresh_once(&storage, &provider, &library, at(10_000)).await;
        let second = refresh_once(&storage, &provider, &library, at(20_000)).await;

        let artist = storage
            .albums()
            .by_id(album_id)
            .await
            .expect("read the album")
            .expect("the album exists")
            .artist_id;
        assert_eq!(
            vec![LibraryChange::new(
                MediaType::Music,
                LibraryChangeAction::Changed,
                artist
            )],
            library.told(),
            "the artist's open page is told of the pass that changed an album, and only of it",
        );
        assert_eq!(
            (
                before,
                vec![(1, 3, EditionExtra::Optional)],
                (0, 1, 1),
                (0, 0),
            ),
            (
                tracklist(&storage, album_id).await,
                edition_marks(&storage, album_id).await,
                (first.considered, first.judged, first.made_optional),
                (second.judged, second.made_optional),
            ),
            "only the file-less bonus remix becomes optional; the canonical-only Money is \
             not added, no track moves, and the album is compared once",
        );
    }

    // The refresh's own path compares an album too, including one it stamps
    // "mismatched" because its tracks and the edition are not the same release —
    // the legacy superset case itself — with the one listing it fetched.
    #[tokio::test]
    async fn a_mismatched_album_still_gets_its_extras_made_optional() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
        store_tracks(
            &storage,
            album_ids[0],
            &[
                (1, 1, "Speak to Me", REC_1),
                (1, 2, "Time", REC_3),
                (2, 1, "Bonus", REC_4),
            ],
        )
        .await;
        let provider = provider_with_recordings(
            ALBUM_RG,
            vec![
                recorded(1, 1, "Speak to Me", REC_1),
                recorded(1, 2, "Time", REC_3),
            ],
        );

        let metrics = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;

        assert_eq!(
            ((1, 1, 1, 1), vec![(2, 1, EditionExtra::Optional)], 3, 1),
            (
                (
                    metrics.considered,
                    metrics.mismatched,
                    metrics.judged,
                    metrics.made_optional,
                ),
                edition_marks(&storage, album_ids[0]).await,
                tracklist(&storage, album_ids[0]).await.len(),
                provider.calls(MusicCall::AlbumTracks),
            ),
            "the second disc the edition lacks is optional, the album keeps every track, and \
             the comparison reuses the refresh's one listing",
        );
    }

    // An unmonitored album the refresh fills is not compared; once the operator
    // monitors it, the next tick compares it. The artist's monitored,
    // track-less album keeps the artist in the walk and is compared as it is
    // populated.
    #[tokio::test]
    async fn an_unmonitored_album_is_compared_only_once_it_is_monitored() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, false), (ALBUM_RG_2, true)]).await;
        store_tracks(
            &storage,
            album_ids[0],
            &[
                (1, 1, "Speak to Me", REC_1),
                (1, 2, "Time", REC_3),
                (2, 1, "Bonus", REC_4),
            ],
        )
        .await;
        let provider = provider_with_recordings(
            ALBUM_RG,
            vec![
                recorded(1, 1, "Speak to Me", REC_1),
                recorded(1, 2, "Time", REC_3),
            ],
        )
        .with_tracks(&mbid(ALBUM_RG_2), vec![recorded(1, 1, "Money", NEW_1)]);

        let unmonitored =
            refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;
        let marks_while_unmonitored = edition_marks(&storage, album_ids[0]).await;
        storage
            .albums()
            .update(
                album_ids[0],
                &AlbumUpdate {
                    monitored: Some(true),
                    ..AlbumUpdate::default()
                },
            )
            .await
            .expect("monitor the album");
        let monitored = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(20_000)).await;

        assert_eq!(
            (
                (2, 1, 0),
                Vec::new(),
                (1, 1),
                vec![(2, 1, EditionExtra::Optional)],
            ),
            (
                (
                    unmonitored.considered,
                    unmonitored.judged,
                    unmonitored.made_optional
                ),
                marks_while_unmonitored,
                (monitored.judged, monitored.made_optional),
                edition_marks(&storage, album_ids[0]).await,
            ),
            "the unmonitored album is refreshed but not compared; monitored, it is compared",
        );
    }

    // A track the operator wanted again stays wanted: no later refresh of the
    // album — not even a second comparison of it — makes it optional again.
    #[tokio::test]
    async fn a_track_the_operator_wanted_again_stays_wanted_across_refreshes() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (album_id, ids, provider) = seed_legacy_superset(&storage).await;
        refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;
        assert!(
            storage
                .tracks()
                .set_edition_extra(album_id, ids[2], EditionExtra::Wanted)
                .await
                .expect("re-want"),
            "the optional track takes the operator's choice",
        );

        let next_tick = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(20_000)).await;

        assert_eq!(
            ((0, 0), vec![(1, 3, EditionExtra::Wanted)]),
            (
                (next_tick.judged, next_tick.made_optional),
                edition_marks(&storage, album_id).await,
            ),
            "the next tick leaves the compared album alone: the re-wanted track stays wanted",
        );
    }

    // A stored tracklist that shares no track with the standard edition is a
    // different release, not a larger edition: none of it is made optional, so
    // the album is never left with nothing to want.
    #[tokio::test]
    async fn an_album_sharing_no_track_with_its_edition_makes_nothing_optional() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(ALBUM_RG, true)]).await;
        store_tracks(
            &storage,
            album_ids[0],
            &[(1, 1, "Alpha", REC_1), (1, 2, "Beta", REC_2)],
        )
        .await;
        storage
            .albums()
            .mark_tracks_refreshed(album_ids[0], at(0))
            .await
            .expect("legacy stamp");
        let provider = provider_with_recordings(
            ALBUM_RG,
            vec![
                recorded(1, 1, "Gamma", NEW_1),
                recorded(1, 2, "Delta", NEW_2),
            ],
        );

        let first = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;
        let second = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(20_000)).await;

        assert_eq!(
            ((1, 0), 0, Vec::new()),
            (
                (first.judged, first.made_optional),
                second.judged,
                edition_marks(&storage, album_ids[0]).await,
            ),
            "the album is compared once and nothing is marked",
        );
    }

    // A release group the provider no longer knows leaves nothing to compare
    // with: the album is stamped compared and nothing is marked.
    #[tokio::test]
    async fn an_album_whose_release_group_is_gone_is_compared_once_and_keeps_every_track() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (album_id, _, _) = seed_legacy_superset(&storage).await;

        let first = refresh_once(
            &storage,
            &gone_provider(),
            &NoopLibraryPublisher,
            at(10_000),
        )
        .await;
        let second = refresh_once(
            &storage,
            &gone_provider(),
            &NoopLibraryPublisher,
            at(20_000),
        )
        .await;

        assert_eq!(
            (1, 0, Vec::new()),
            (
                first.judged,
                second.judged,
                edition_marks(&storage, album_id).await,
            ),
            "the album is compared once, on the first tick, and no track is marked",
        );
    }

    // An unreachable provider leaves the album uncompared for a later tick.
    #[tokio::test]
    async fn an_unreachable_provider_leaves_the_album_to_compare_next_tick() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (album_id, _, provider) = seed_legacy_superset(&storage).await;

        let failed = refresh_once(
            &storage,
            &unreachable_provider(),
            &NoopLibraryPublisher,
            at(10_000),
        )
        .await;
        let retried = refresh_once(&storage, &provider, &NoopLibraryPublisher, at(20_000)).await;

        assert_eq!(
            ((1, 0), 1, vec![(1, 3, EditionExtra::Optional)]),
            (
                (failed.errored, failed.judged),
                retried.judged,
                edition_marks(&storage, album_id).await,
            ),
            "the unreachable tick counts a failure and compares nothing; the next tick \
             compares the album and marks its file-less extra",
        );
    }

    fn recorded(disc: u16, number: u16, title: &str, recording: &str) -> TrackMetadata {
        TrackMetadata {
            mb_id: Some(mbid(recording)),
            ..track(disc, number, title)
        }
    }

    fn slot(disc: u16, number: u16, title: &str, recording: Option<&str>) -> Slot {
        (disc, number, title.to_owned(), recording.map(str::to_owned))
    }

    fn provider_with_recordings(rg: &str, tracks: Vec<TrackMetadata>) -> FakeMusicMetadataProvider {
        FakeMusicMetadataProvider::new().with_tracks(&mbid(rg), tracks)
    }

    // A release group whose larger edition repeats a song of the standard
    // edition under another recording, as MusicBrainz lists them (the release
    // browse and both releases under cider-metadata's fixtures).
    struct StandardRepeat {
        release_group: &'static str,
        fixture: &'static str,
        standard: &'static str,
        larger: &'static str,
    }

    // Copied from library_scan_pipeline.rs's test module, which serves the same fixtures.
    const MUSICBRAINZ_USER_AGENT: &str =
        "cider/0.1.0 (+https://github.com/kostovster/cider; test@example.com)";

    fn musicbrainz_fixture(name: &str) -> Value {
        let file = format!(
            "{}/../../crates/cider-metadata/tests/fixtures/musicbrainz/{name}.json",
            env!("CARGO_MANIFEST_DIR")
        );
        let text = fs::read_to_string(&file).expect("the MusicBrainz fixture reads");
        serde_json::from_str(&text).expect("the MusicBrainz fixture parses")
    }

    async fn standard_repeat_musicbrainz(case: &StandardRepeat) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/ws/2/release"))
            .and(query_param("release-group", case.release_group))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(musicbrainz_fixture(&format!(
                    "release_browse_{}",
                    case.fixture
                ))),
            )
            .mount(&server)
            .await;
        for release in [case.standard, case.larger] {
            Mock::given(method("GET"))
                .and(path(format!("/ws/2/release/{release}")))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(musicbrainz_fixture(&format!(
                        "release_{}_{}",
                        case.fixture,
                        &release[..8]
                    ))),
                )
                .mount(&server)
                .await;
        }
        server
    }

    fn musicbrainz_at(server: &MockServer) -> MusicBrainzProvider {
        let base = BaseUrl::parse(&format!("{}/ws/2/", server.uri())).expect("the base url parses");
        let config = MusicBrainzConfig::new(MUSICBRAINZ_USER_AGENT.to_owned())
            .expect("the user agent is accepted")
            .with_base_url(base);
        MusicBrainzProvider::create(config).expect("the provider builds")
    }

    async fn judged_larger_edition(case: &StandardRepeat) -> Vec<(u16, u16, EditionExtra)> {
        let server = standard_repeat_musicbrainz(case).await;
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_ids = seed_artist(&storage, &[(case.release_group, true)]).await;
        let larger = musicbrainz_at(&server)
            .edition_tracks(&mbid(case.larger))
            .await
            .expect("the larger edition reads");
        let tracks: Vec<(u16, u16, &str, &str)> = larger
            .iter()
            .map(|track| {
                (
                    track.disc_number,
                    track.track_number,
                    track.title.as_str(),
                    track
                        .mb_id
                        .as_ref()
                        .expect("every listed track has a recording")
                        .as_str(),
                )
            })
            .collect();
        store_tracks(&storage, album_ids[0], &tracks).await;
        storage
            .albums()
            .mark_tracks_refreshed(album_ids[0], at(0))
            .await
            .expect("the album is refreshed");

        refresh_once(
            &storage,
            &musicbrainz_at(&server),
            &NoopLibraryPublisher,
            at(10_000),
        )
        .await;
        edition_marks(&storage, album_ids[0]).await
    }

    fn optional(slots: &[(u16, u16)]) -> Vec<(u16, u16, EditionExtra)> {
        slots
            .iter()
            .map(|&(disc, number)| (disc, number, EditionExtra::Optional))
            .collect()
    }

    // Electro Deluxe, Home: the collector's edition's disc 2 opens with Smoke
    // (recording 6571f88e), which the standard edition lists once, at 1-7
    // (5e5c35f7).
    #[tokio::test]
    async fn homes_second_smoke_on_the_bonus_disc_becomes_optional() {
        let marks = judged_larger_edition(&StandardRepeat {
            release_group: "44935620-1ebc-4988-8825-158f7cacb73e",
            fixture: "home",
            standard: "0f34c5c5-d445-4988-9ac6-5c4d9a3ca807",
            larger: "24036e7c-ef22-40db-a688-d30f2b9f4b44",
        })
        .await;

        assert_eq!(
            optional(&[(2, 1), (2, 2), (2, 3), (2, 4), (2, 5), (2, 6)]),
            marks,
            "the whole bonus disc is optional, its Smoke too: the standard Smoke is disc \
             1's by recording",
        );
    }

    // Gregory Porter, Liquid Spirit: the deluxe edition lists Water Under
    // Bridges at 4 (4ad2ebe8) and again at 15 (aa49dd6a); the standard edition
    // once (4ad2ebe8).
    #[tokio::test]
    async fn liquid_spirits_second_water_under_bridges_becomes_optional() {
        let marks = judged_larger_edition(&StandardRepeat {
            release_group: "eb676be9-13af-42b0-9ad2-b066d3313462",
            fixture: "liquid_spirit",
            standard: "5517ec30-b391-4141-bf6c-f8365f8934a7",
            larger: "34a597d4-2708-4e57-acb5-b3b0d0d880fa",
        })
        .await;

        assert_eq!(
            optional(&[(1, 15), (1, 16), (1, 17), (1, 18)]),
            marks,
            "the deluxe bonus tracks are optional, the second Water Under Bridges too",
        );
    }

    // Yael Naïm, Older: the deluxe edition's disc 2 repeats Coward twice and
    // Trapped once under other recordings; the standard edition lists each
    // once, on disc 1's recordings.
    #[tokio::test]
    async fn olders_disc_two_coward_and_trapped_repeats_become_optional() {
        let marks = judged_larger_edition(&StandardRepeat {
            release_group: "a970c07b-3b11-4162-980e-96017f5063be",
            fixture: "older",
            standard: "2132c646-cdb9-4860-bf3e-631b9f01599f",
            larger: "9fac9bdc-c2c6-4b69-8268-f3dd3af51408",
        })
        .await;

        assert_eq!(
            optional(&(1..=13).map(|number| (2, number)).collect::<Vec<_>>()),
            marks,
            "every track of disc 2 is optional, its Coward and Trapped repeats too",
        );
    }

    async fn store_tracks(
        storage: &Storage,
        album_id: i64,
        tracks: &[(u16, u16, &str, &str)],
    ) -> Vec<i64> {
        let mut ids = Vec::new();
        for (disc, number, title, recording) in tracks {
            let stored = storage
                .tracks()
                .create(&NewTrack {
                    album_id,
                    mb_id: Some(mbid(recording)),
                    disc_number: *disc,
                    track_number: *number,
                    title: (*title).to_owned(),
                    duration_ms: Some(200_000),
                })
                .await
                .expect("store a seeded track");
            ids.push(stored.id);
        }
        ids
    }

    async fn store_file(storage: &Storage, track_id: i64, path: &str) {
        storage
            .track_files()
            .insert(&cider_storage::test_util::track_file(
                track_id,
                path.to_owned(),
                1_000,
                Some(QualityTier::Flac),
                None,
                at(500),
            ))
            .await
            .expect("store a seeded track file");
    }

    async fn tracklist(storage: &Storage, album_id: i64) -> Vec<Slot> {
        storage
            .tracks()
            .by_album(album_id)
            .await
            .expect("album tracks")
            .into_iter()
            .map(|track| {
                (
                    track.disc_number,
                    track.track_number,
                    track.title,
                    track.mb_id.map(|id| id.as_str().to_owned()),
                )
            })
            .collect()
    }

    async fn file_paths(storage: &Storage, track_id: i64) -> Vec<String> {
        storage
            .track_files()
            .by_track(track_id)
            .await
            .expect("track files")
            .into_iter()
            .map(|file| file.path)
            .collect()
    }

    async fn slot_file_paths(
        storage: &Storage,
        album_id: i64,
        disc: u16,
        number: u16,
    ) -> Vec<String> {
        match storage
            .tracks()
            .by_album(album_id)
            .await
            .expect("slot lookup")
            .into_iter()
            .find(|track| (track.disc_number, track.track_number) == (disc, number))
        {
            Some(track) => file_paths(storage, track.id).await,
            None => Vec::new(),
        }
    }
}
