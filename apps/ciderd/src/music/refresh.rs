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
mod test;
