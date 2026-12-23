//! Music-library composition: the seams the music REST surface needs,
//! wired from owned adapters.
//!
//! The API may not name the adapter crates (`cider-metadata`, `cider-download`)
//! the music orchestration collaborators come from, so the composition root
//! holds them.
//!
//! **Track population is lazy.** The per-album track lists are NOT fetched
//! here: fanning out a `album_tracks` call per release group at add time would
//! issue dozens-to-hundreds of rate-limited requests (1 req/sec) and stall the
//! add. Tracks are populated on demand when an album is monitored / searched /
//! imported.
//!
//! `None` provider → the music surface stays unwired (the composition root leaves
//! the ports `None`), so the routes / tools fail closed.

use jiff::civil;
use jiff::tz::TimeZone;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use async_trait::async_trait;
use jiff::Timestamp;

use cider_api::config_routes::time;
use cider_api::music_routes::port::{
    AddArtist, AlbumAddition, AlbumDetail, ArtistDetail, ArtistLibrary, ArtistListFilter,
    ArtistPatch, ManualImportDownload, TrackWantOutcome,
};
use cider_core::{
    Album, AlbumMetadata, AlbumMetadataSearchResult, Artist, ArtistMetadata,
    ArtistMetadataSearchResult, EditionExtra, GrabTargetKind, MbId, MediaType, MetadataProfile,
    QualityProfile, TitledAlbum, TrackHistory, TrackHistoryKind,
};
use cider_events::{AlbumGrabbed, Event, EventBus, LibraryPublisher};
use cider_import::music::MusicImportPipeline;
use cider_import::music::rejudge::RejudgeSources;
use cider_import::settle::fingerprint::Program;
use cider_import::{AdoptionLock, AlbumRescanSummary, ImportError, TitleLevel, reference};
use cider_mediaserver::{JellyfinClient, LibraryNotifier, PlexClient};
use cider_metadata::wikimedia::ArtistEnrichmentSource;
use cider_metadata::{MetadataError, MusicMetadataProviderCore, ReleaseGroupLookup};
use cider_search::{
    AdapterCache, AlbumCandidates, AlbumRequest, CandidatesFor, Credit, FailedLeg, GrabRelease,
    IndexerFailureView, IndexerFailures, PushRequest, PushTarget, ReleaseOrigin, ReleaseSearchView,
    ReleaseView, SearchService, SearchTarget, TargetedSearch,
};
use cider_storage::{
    AlbumCounts, AlbumUpdate, ArtistUpdate, ArtistWrite, GrabTarget, GrabbedBy, NewAlbum,
    NewArtist, NewTrackHistory, Storage, StorageError, StudioMonitoring,
};

use crate::acquire::query::SearchCategories;
use crate::acquire::{self, ClientRouter, MUSIC_TRANSPORTS, StoredClients};
use crate::config::CiderdConfig;
use crate::library_publisher;
use crate::library_scan::Unanswered;
use crate::search_budget::{BUDGET_GRACE, SEARCH_MONITORED_BUDGET, gather_until_deadline};

const SOULSEEK_LEG: &str = "Soulseek";
// The failure's own text is storage detail, which never reaches the wire.
const SOULSEEK_LEG_FAILED: &str = "Soulseek search failed";

mod download_lock;
mod fill;
mod import;
mod manual_import;
mod refresh;
mod rejudge_plan;
mod rss;

pub use download_lock::DownloadKey;
use fill::OpenGrabs;
#[cfg(test)]
use refresh::refresh_once;
pub use refresh::run_track_refresh_loop;
pub use refresh::{ListedTracks, Tracklist, edition_takes_every_file, ensure_album_tracks};
pub use rejudge_plan::print_rejudge_plan;
pub use rss::run_music_search_loop;

/// The album [`MusicCollaborators::add_album`] resolved a release group to.
pub enum AlbumAdd {
    /// A new album row.
    Created(Album),
    /// The artist's album already stored under the release-group id the provider
    /// answered with: the one a merged release group lives on as.
    Stored(Album),
    /// The provider does not know the release group, refuses its lookup in a way
    /// a retry would meet again, or answers with a group another artist's album
    /// holds.
    Unknown,
}

/// The artist [`MusicCollaborators::add_artist_without_discography`] resolved
/// an artist id to.
pub enum ArtistAdd {
    /// A new artist row, unmonitored, holding no album.
    Created(Artist),
    /// The artist already stored under the id when the create collided.
    Stored(Artist),
    /// The provider does not know the artist, or refuses its lookup in a way a
    /// retry would meet again.
    Unknown,
}

struct Discography {
    listed: Vec<AlbumMetadata>,
    pick: Option<Pick>,
}

impl Discography {
    fn picking(listed: Vec<AlbumMetadata>, album: AlbumMetadata) -> Self {
        // A merged pick answers as the group it survives as, which the list may already hold.
        let pick = if listed.iter().any(|group| group.mb_id == album.mb_id) {
            Pick::Listed(album.mb_id)
        } else {
            Pick::LeftOut(album)
        };
        Self {
            listed,
            pick: Some(pick),
        }
    }
}

enum Pick {
    Listed(MbId),
    LeftOut(AlbumMetadata),
}

impl Pick {
    const fn mb_id(&self) -> &MbId {
        match self {
            Self::Listed(mb_id) => mb_id,
            Self::LeftOut(album) => &album.mb_id,
        }
    }
}

/// The owned music-library collaborators, shared behind an `Arc` by the REST
/// [`ArtistLibrary`] port.
pub struct MusicCollaborators {
    storage: Storage,
    adapter_cache: AdapterCache,
    metadata: Arc<dyn MusicMetadataProviderCore>,
    events: Arc<EventBus>,
    notifiers: Vec<Arc<dyn LibraryNotifier>>,
    // `None` leaves the add path and the refresh enrichment pass no-ops.
    enrichment: Option<Box<dyn ArtistEnrichmentSource>>,
    // The per-download locks the import loop and the manual import share, so the loop never deletes a download a manual import is reading.
    download_locks: download_lock::DownloadLocks,
    adoptions: AdoptionLock,
    held_names: fill::HeldNames,
}

/// Build the music-library collaborators from config, or `None` when
/// the MusicBrainz `user_agent` is unset.
///
/// Keyless Wikimedia enrichment is optional: a build failure downgrades to "no
/// enrichment" rather than failing the whole music surface.
///
/// # Errors
/// Returns an error string when a present User-Agent fails to build.
pub fn build_collaborators(
    storage: Storage,
    config: &CiderdConfig,
    events: Arc<EventBus>,
    adapter_cache: AdapterCache,
    plex: Option<Arc<PlexClient>>,
    jellyfin: Option<Arc<JellyfinClient>>,
) -> Result<Option<MusicCollaborators>, String> {
    let Some(provider) = crate::adapters::build_musicbrainz(&config.metadata.music)? else {
        return Ok(None);
    };
    tracing::info!(
        provider = MusicMetadataProviderCore::name(&provider),
        "music-metadata provider configured",
    );
    let collaborators = MusicCollaborators::new(
        storage,
        Box::new(provider),
        events,
        plex,
        jellyfin,
        adapter_cache,
    );
    Ok(Some(
        match crate::adapters::build_wikimedia(&config.metadata.music) {
            Ok(Some(client)) => {
                tracing::info!("wikimedia artist enrichment configured");
                collaborators.with_enrichment(Box::new(client))
            }
            Ok(None) => collaborators,
            Err(err) => {
                tracing::warn!(error = %err, "wikimedia enrichment failed to build; artists will carry no image/bio");
                collaborators
            }
        },
    ))
}

impl MusicCollaborators {
    /// Assemble the collaborators from the built music-metadata provider
    /// (MusicBrainz in production; a fake in tests), the running webhook bus the
    /// import pipeline publishes album-grain events on, and the optional Plex
    /// and Jellyfin clients whose music libraries the import refreshes.
    #[must_use]
    pub fn new(
        storage: Storage,
        metadata: Box<dyn MusicMetadataProviderCore>,
        events: Arc<EventBus>,
        plex: Option<Arc<PlexClient>>,
        jellyfin: Option<Arc<JellyfinClient>>,
        adapter_cache: AdapterCache,
    ) -> Self {
        Self {
            storage,
            adapter_cache,
            metadata: Arc::from(metadata),
            events,
            notifiers: crate::adapters::media_servers(plex, jellyfin),
            enrichment: None,
            download_locks: download_lock::DownloadLocks::default(),
            adoptions: AdoptionLock::default(),
            held_names: fill::HeldNames::default(),
        }
    }

    /// The tracks item fill leaves out while another file holds their name.
    #[must_use]
    pub const fn held_names(&self) -> &fill::HeldNames {
        &self.held_names
    }

    /// The lock an album rescan and an import's replacement of a held file take
    /// their turn on.
    #[must_use]
    pub fn adoptions(&self) -> AdoptionLock {
        self.adoptions.clone()
    }

    /// Re-judge the recorded files the import's length rule refuses, through
    /// `fingerprints` when given and until `stopping` is set, then tell
    /// `library` once of each artist whose album gained or lost a file.
    pub async fn rejudge_recorded_files(
        &self,
        library: &dyn LibraryPublisher,
        fingerprints: Option<&Program>,
        stopping: &AtomicBool,
        at: Timestamp,
    ) {
        let sources = RejudgeSources {
            storage: &self.storage,
            listings: self.metadata.as_ref(),
            fingerprints,
            stopping,
        };
        let summary =
            cider_import::music::rejudge::run(&sources, &self.adoptions, &self.notifiers, at).await;
        library_publisher::publish_changed(library, MediaType::Music, &summary.artists);
    }

    /// Record the files lying unrecorded in the album folders on the albums'
    /// missing tracks, then tell `library` once of each artist a file was
    /// recorded for.
    pub async fn record_unrecorded_files(&self, library: &dyn LibraryPublisher, at: Timestamp) {
        let summary =
            cider_import::music::unrecorded::run(&self.storage, &self.adoptions, at).await;
        library_publisher::publish_changed(library, MediaType::Music, &summary.artists);
    }

    /// Attach the keyless image/bio enrichment source (Wikimedia in production).
    /// Without it the add path and refresh enrichment pass are no-ops.
    #[must_use]
    pub fn with_enrichment(mut self, enrichment: Box<dyn ArtistEnrichmentSource>) -> Self {
        self.enrichment = Some(enrichment);
        self
    }

    /// The MusicBrainz provider.
    pub fn metadata(&self) -> Arc<dyn MusicMetadataProviderCore> {
        Arc::clone(&self.metadata)
    }

    /// The bundle's media servers, Plex first.
    #[must_use]
    pub fn notifiers(&self) -> &[Arc<dyn LibraryNotifier>] {
        &self.notifiers
    }

    /// The held enrichment source, when one is wired.
    pub(super) fn enrichment(&self) -> Option<&dyn ArtistEnrichmentSource> {
        self.enrichment.as_deref()
    }

    pub(super) const fn storage(&self) -> &Storage {
        &self.storage
    }

    // The app-scoped adapter cache holds the Soulseek search budget every music search spends.
    fn search(&self) -> SearchService<'_> {
        SearchService::new(&self.storage, self.adapter_cache.clone())
    }

    /// The running webhook bus.
    pub(super) fn events(&self) -> &EventBus {
        &self.events
    }

    async fn require_metadata_profile(
        &self,
        metadata_profile_id: i64,
    ) -> Result<MetadataProfile, ImportError> {
        self.storage
            .metadata_profiles()
            .by_id(metadata_profile_id)
            .await?
            .ok_or_else(|| ImportError::InvalidReference {
                kind: "metadata_profile",
                detail: format!("metadata profile {metadata_profile_id} does not exist"),
            })
    }

    async fn require_artist_references(
        &self,
        request: &AddArtist,
    ) -> Result<MetadataProfile, ImportError> {
        reference::require_root_folder(&self.storage, request.root_folder_id, MediaType::Music)
            .await?;
        reference::require_quality_profile(
            &self.storage,
            request.quality_profile_id,
            MediaType::Music,
        )
        .await?;
        self.require_metadata_profile(request.metadata_profile_id)
            .await
    }

    // `None` for an album the library lacks and for one another artist holds, so a wrong-artist path is a clean not-found, never a cross-artist change.
    async fn album_of(&self, artist_id: i64, album_id: i64) -> Result<Option<Album>, ImportError> {
        Ok(self
            .storage
            .albums()
            .by_id(album_id)
            .await?
            .filter(|album| album.artist_id == artist_id))
    }

    fn import_pipeline(&self) -> MusicImportPipeline<'_> {
        MusicImportPipeline::new(
            &self.storage,
            &self.events,
            &self.notifiers,
            self.adoptions(),
        )
    }

    // Fires no backlog search; populates no tracks (lazy — see module docs).
    async fn add_artist(&self, request: &AddArtist, now: Timestamp) -> Result<Artist, ImportError> {
        let profile = self.require_artist_references(request).await?;

        let provider = &self.metadata;
        let metadata = provider
            .get_artist_by_mbid(&request.mb_id)
            .await
            .map_err(map_metadata_error)?;
        let wikidata_qid = metadata.wikidata_qid.clone();
        let listed = provider
            .artist_release_groups(&request.mb_id)
            .await
            .map_err(map_metadata_error)?;
        let Discography { listed, pick } = self.with_pick(request, listed).await?;
        let picked_group = pick.as_ref().map(Pick::mb_id).cloned();
        self.refuse_another_artists_pick(request, picked_group.as_ref())
            .await?;
        let left_out = match pick {
            Some(Pick::LeftOut(album)) => Some(album),
            Some(Pick::Listed(_)) | None => None,
        };

        let artist = self
            .storage
            .artists()
            .create(&new_artist(request, metadata, now))
            .await?;

        // Populate the discography. The artist repo exposes no transactional
        // create-with-children (unlike the series repo's `create_with_children`),
        // so an album insert that fails mid-loop would otherwise leave a partial
        // add — an artist row + a subset of albums — that also blocks a retry on
        // the unique `mb_id` constraint. Roll back by deleting the just-created
        // artist (its albums cascade on the FK) so the add is all-or-nothing from
        // the caller's view, then surface the original error.
        let discography = listed
            .into_iter()
            .map(|album| (album, true))
            .chain(left_out.map(|album| (album, false)));
        for (album, listed) in discography {
            // Top-level artist monitored is DERIVED from the albums: an explicit
            // `monitored: false` on the add means monitor no album
            // (children-all-unmonitored); otherwise the release the operator
            // picked is the only one monitored, and with none picked the
            // profile's `allowed_release_types` decides per album.
            let picked = picked_group.as_ref() == Some(&album.mb_id);
            let monitored = request.monitored
                && match picked_group {
                    Some(_) => picked,
                    None => profile.allowed_release_types.contains(&album.release_type),
                };
            match self
                .store_new_album(&new_album(artist.id, album, monitored), listed)
                .await
            {
                Ok(_) => {}
                // MusicBrainz lists a release group under every artist it
                // credits, while an album belongs to one artist
                // (`albums.mb_id` is unique): a group another artist's album
                // holds stays with that artist.
                Err(StorageError::AlreadyExists(_)) if !picked => {}
                Err(err) => {
                    // Best-effort rollback; if the cleanup delete itself fails,
                    // the original insert error is still the one returned (the
                    // more actionable cause).
                    let _ = self.storage.artists().delete(artist.id).await;
                    return Err(ImportError::from(err));
                }
            }
        }

        self.enrich_artist(artist.id, wikidata_qid.as_deref(), now)
            .await;
        // Re-read so the returned record carries the now-derived `monitored`
        // (the `create` above ran before any album existed, so its derived value
        // was `false`). Fall back to the created row if the re-read races a delete.
        Ok(self
            .storage
            .artists()
            .by_id(artist.id)
            .await?
            .unwrap_or(artist))
    }

    async fn store_new_album(&self, album: &NewAlbum, listed: bool) -> Result<Album, StorageError> {
        let albums = self.storage.albums();
        if listed {
            albums.create(album).await
        } else {
            albums.create_left_out(album).await
        }
    }

    async fn with_pick(
        &self,
        request: &AddArtist,
        listed: Vec<AlbumMetadata>,
    ) -> Result<Discography, ImportError> {
        let Some(picked) = request.release_group.as_ref() else {
            return Ok(Discography { listed, pick: None });
        };
        if listed.iter().any(|album| &album.mb_id == picked) {
            return Ok(Discography {
                listed,
                pick: Some(Pick::Listed(picked.clone())),
            });
        }
        match self
            .metadata
            .credited_release_group(&request.mb_id, picked)
            .await
        {
            Ok(Some(lookup)) => Ok(Discography::picking(listed, lookup.album)),
            Ok(None) | Err(MetadataError::NotFound) => Err(ImportError::ReleaseGroupNotListed {
                release_group: picked.as_str().to_owned(),
            }),
            Err(err) => Err(map_metadata_error(err)),
        }
    }

    // An artist the library already has is refused by its create, whose answer names that.
    async fn refuse_another_artists_pick(
        &self,
        request: &AddArtist,
        pick: Option<&MbId>,
    ) -> Result<(), ImportError> {
        let (Some(picked), Some(pick)) = (request.release_group.as_ref(), pick) else {
            return Ok(());
        };
        match self.storage.albums().holding(pick).await? {
            Some(held) => {
                let tracked = self.storage.artists().by_mb_id(&request.mb_id).await?;
                if tracked.is_some_and(|artist| artist.id == held.artist_id) {
                    Ok(())
                } else {
                    Err(held_by_another_artist(picked))
                }
            }
            None => Ok(()),
        }
    }

    /// Add the artist `request` names without its discography, or resolve the
    /// artist already stored under its id when the create collided;
    /// [`Unanswered`] when the provider did not answer the lookup.
    ///
    /// # Errors
    /// [`ImportError`] when a reference in `request` is missing or the artist
    /// cannot be read or written.
    pub async fn add_artist_without_discography(
        &self,
        request: &AddArtist,
        now: Timestamp,
    ) -> Result<Result<ArtistAdd, Unanswered>, ImportError> {
        self.require_artist_references(request).await?;
        let provider = &self.metadata;
        match provider.get_artist_by_mbid(&request.mb_id).await {
            Ok(metadata) => self.store_artist(request, metadata, now).await.map(Ok),
            Err(err) => Ok(unresolved_artist(&request.mb_id, err)),
        }
    }

    async fn store_artist(
        &self,
        request: &AddArtist,
        metadata: ArtistMetadata,
        now: Timestamp,
    ) -> Result<ArtistAdd, ImportError> {
        let wikidata_qid = metadata.wikidata_qid.clone();
        let created = self
            .storage
            .artists()
            .create(&new_artist(request, metadata, now))
            .await;
        if let Ok(artist) = &created {
            self.enrich_artist(artist.id, wikidata_qid.as_deref(), now)
                .await;
        }
        match created {
            Ok(artist) => Ok(ArtistAdd::Created(artist)),
            Err(StorageError::AlreadyExists(entity)) => self
                .storage
                .artists()
                .by_mb_id(&request.mb_id)
                .await?
                .map(ArtistAdd::Stored)
                .ok_or(ImportError::Storage(StorageError::AlreadyExists(entity))),
            Err(err) => Err(ImportError::from(err)),
        }
    }

    /// Add the album `release_group` names to `artist`, unmonitored, or resolve
    /// the artist's album already stored under the release group the provider
    /// answers with; [`Unanswered`] when the provider did not answer the
    /// lookup. Populates no tracks.
    ///
    /// # Errors
    /// [`ImportError`] when the album cannot be read or written.
    pub async fn add_album(
        &self,
        artist: &Artist,
        release_group: &MbId,
    ) -> Result<Result<AlbumAdd, Unanswered>, ImportError> {
        match self.metadata.release_group(release_group).await {
            Ok(lookup) => self.store_album(artist, lookup, false).await.map(Ok),
            Err(err) => {
                tracing::warn!(
                    release_group = release_group.as_str(),
                    error = %err,
                    "music album add could not look the release group up",
                );
                Ok(Unanswered::of(MediaType::Music, err).map_or(Ok(AlbumAdd::Unknown), Err))
            }
        }
    }

    async fn store_album(
        &self,
        artist: &Artist,
        lookup: ReleaseGroupLookup,
        monitored: bool,
    ) -> Result<AlbumAdd, ImportError> {
        let listed = artist
            .mb_id
            .as_ref()
            .is_some_and(|mb_id| lookup.is_listed_for(mb_id));
        let album = lookup.album;
        // MusicBrainz answers a merged release group's lookup with the group it
        // survives as, which may already be in the library or have been merged
        // into another album, and a manual add may have stored the group since
        // the caller looked. Under another artist it is not the album this
        // candidate names.
        let answered = album.mb_id.clone();
        let albums = self.storage.albums();
        let stored = |held: Option<Album>| {
            held.filter(|stored| stored.artist_id == artist.id)
                .map_or(AlbumAdd::Unknown, AlbumAdd::Stored)
        };
        match albums.holding(&answered).await? {
            Some(held) => Ok(stored(Some(held))),
            None => match self
                .store_new_album(&new_album(artist.id, album, monitored), listed)
                .await
            {
                Ok(created) => Ok(AlbumAdd::Created(created)),
                Err(StorageError::AlreadyExists(_)) => Ok(stored(albums.holding(&answered).await?)),
                Err(err) => Err(ImportError::from(err)),
            },
        }
    }

    // Monitored as the album page's switch monitors it; another artist's album is never moved.
    async fn monitor_artists_album(
        &self,
        artist: &Artist,
        album: Album,
        release_group: &MbId,
    ) -> Result<AlbumAddition, ImportError> {
        if album.artist_id != artist.id {
            return Err(held_by_another_artist(release_group));
        }
        let monitor = AlbumUpdate {
            monitored: Some(true),
            ..AlbumUpdate::default()
        };
        self.storage
            .albums()
            .update(album.id, &monitor)
            .await?
            .map(AlbumAddition::Monitored)
            .ok_or(ImportError::AlbumNotFound { id: album.id })
    }

    // The credit check is one MusicBrainz request; the artist's discography is never read, so an
    // artist too big to list can still gain an album.
    async fn add_credited_album(
        &self,
        artist: &Artist,
        release_group: &MbId,
    ) -> Result<AlbumAddition, ImportError> {
        let not_listed = || ImportError::ReleaseGroupNotListed {
            release_group: release_group.as_str().to_owned(),
        };
        let Some(artist_mb_id) = artist.mb_id.as_ref() else {
            return Err(not_listed());
        };
        match self
            .metadata
            .credited_release_group(artist_mb_id, release_group)
            .await
        {
            Ok(Some(lookup)) => match self.store_album(artist, lookup, true).await? {
                AlbumAdd::Created(album) => Ok(AlbumAddition::Added(album)),
                AlbumAdd::Stored(album) => {
                    self.monitor_artists_album(artist, album, release_group)
                        .await
                }
                AlbumAdd::Unknown => Err(held_by_another_artist(release_group)),
            },
            Ok(None) | Err(MetadataError::NotFound) => Err(not_listed()),
            Err(err) => Err(map_metadata_error(err)),
        }
    }

    // A transport error leaves the four columns NULL and unstamped so the refresh pass retries.
    async fn enrich_artist(&self, artist_id: i64, wikidata_qid: Option<&str>, now: Timestamp) {
        let (Some(source), Some(qid)) = (self.enrichment(), wikidata_qid) else {
            return;
        };
        match source.fetch_artist(qid).await {
            Ok(enrichment) => {
                let record = to_storage_enrichment(enrichment);
                if let Err(err) = self
                    .storage
                    .artists()
                    .record_enrichment(artist_id, &record, now)
                    .await
                {
                    tracing::warn!(artist_id, error = %err, "add-artist could not persist enrichment");
                }
            }
            Err(err) => {
                tracing::warn!(
                    artist_id,
                    error = %err,
                    "add-artist enrichment hit a transport error; leaving unstamped for a later refresh retry",
                );
            }
        }
    }

    /// Manual search across `artist_id`'s monitored albums, returning the
    /// combined ranked releases (best first), deduped by release id, and the
    /// indexers that failed or timed out in any album's search, every indexer
    /// cut at `budget`.
    pub(super) async fn search_artist_ranked(
        &self,
        artist_id: i64,
        budget: Duration,
    ) -> Result<ReleaseSearchView, ImportError> {
        let Some(artist) = self.storage.artists().by_id(artist_id).await? else {
            return Err(ImportError::ArtistNotFound { id: artist_id });
        };
        let profile = reference::quality_profile(&self.storage, artist.quality_profile_id).await?;
        let albums = self.storage.albums().by_artist(artist_id).await?;
        let service = self.search().with_budget(Some(budget));
        let categories = SearchCategories::MUSIC.set();
        // One query per monitored album (Lidarr's per-album model — never per
        // track), run concurrently under an aggregate deadline below the router
        // timeout so a many-album artist returns partial ranked results instead
        // of the time limit's 503. Every indexer is cut at the budget and the gather
        // waits a grace past it, so an indexer still running then is reported
        // as timed out, never dropped with its query.
        let runs = albums
            .into_iter()
            .filter(|album| album.monitored)
            .map(|album| {
                let query = album_query(&artist.name, &album.title);
                let target = album_target(&artist.name, &album.title);
                let (service, categories, profile) = (&service, &categories, &profile);
                async move {
                    service
                        .music_search(&query, categories, profile, &target)
                        .await
                        .unwrap_or_else(|err| {
                            // Best-effort partial results: a failed query
                            // contributes nothing but must stay diagnosable.
                            tracing::warn!(query = %query, error = %err, "music artist search query failed; continuing with partial results");
                            TargetedSearch::default()
                        })
                }
            });
        let (per_album, timed_out) =
            gather_until_deadline(runs, budget.saturating_add(BUDGET_GRACE)).await;
        if timed_out {
            tracing::warn!(
                artist_id,
                "music search hit its aggregate budget; returning partial ranked results",
            );
        }
        let (kept, failures): (Vec<_>, Vec<_>) = per_album
            .into_iter()
            .map(|found| (found.kept, found.failures))
            .unzip();
        let mut ranked: Vec<ReleaseView> = kept.into_iter().flatten().collect();
        let failures = failures
            .into_iter()
            .fold(IndexerFailures::default(), IndexerFailures::merge);
        cider_search::rank_releases(&mut ranked);
        Ok(ReleaseSearchView::new(ranked, failures))
    }

    async fn search_album_within(
        &self,
        artist_id: i64,
        album_id: i64,
        budget: Duration,
    ) -> Result<ReleaseSearchView, ImportError> {
        let Some(album) = self.album_of(artist_id, album_id).await? else {
            return Err(ImportError::AlbumNotFound { id: album_id });
        };
        let Some(artist) = self.storage.artists().by_id(artist_id).await? else {
            return Err(ImportError::ArtistNotFound { id: artist_id });
        };
        let profile = reference::quality_profile(&self.storage, artist.quality_profile_id).await?;
        let found = self
            .album_candidates(
                &artist,
                &album,
                &album_query(&artist.name, &album.title),
                &profile,
                CandidatesFor::Picker {
                    budget,
                    grace: BUDGET_GRACE,
                },
                Timestamp::now(),
            )
            .await?;
        let mut view = ReleaseSearchView::new(found.kept, found.failures);
        // The picker shows what the other legs found; the leg that failed is
        // named among the failures, never left out without a word.
        match found.failed_leg {
            Some(FailedLeg::Soulseek(err)) => {
                tracing::warn!(
                    album_id,
                    error = ?err,
                    "soulseek album leg failed; returning the picker's other results",
                );
                view.failures.push(IndexerFailureView {
                    indexer: SOULSEEK_LEG.to_owned(),
                    reason: SOULSEEK_LEG_FAILED.to_owned(),
                });
            }
            Some(FailedLeg::ArtistPack(err)) => tracing::warn!(
                album_id,
                error = %err,
                "artist-level pack fallback failed; returning the album-scoped picker result",
            ),
            None => {}
        }
        Ok(view)
    }

    async fn album_candidates(
        &self,
        artist: &Artist,
        album: &Album,
        album_query: &str,
        profile: &QualityProfile,
        purpose: CandidatesFor<'_>,
        now: Timestamp,
    ) -> Result<AlbumCandidates, ImportError> {
        let open = OpenGrabs::read(&self.storage).await?;
        let artist_query = artist_query(&artist.name);
        let categories = SearchCategories::MUSIC.set();
        let request = AlbumRequest {
            album: TitledAlbum {
                artist: &artist.name,
                title: &album.title,
                release_type: album.release_type,
            },
            album_id: album.id,
            credit: &Credit::of(artist),
            album_query,
            album_target: &album_target(&artist.name, &album.title),
            artist_query: &artist_query,
            artist_target: &artist_target(&artist.name),
            categories: &categories,
            profile,
            held: open.folders(),
            purpose,
        };
        self.search()
            .album_candidates(&request, now)
            .await
            .map_err(acquire::map_search_error)
    }

    async fn remove_album_files_from_disk(
        &self,
        level: TitleLevel,
        album_ids: &[i64],
    ) -> Result<(), ImportError> {
        let roots = self
            .storage
            .root_folders()
            .paths_for(MediaType::Music)
            .await?;
        let mut paths = Vec::new();
        for &album_id in album_ids {
            for track in self.storage.tracks().by_album(album_id).await? {
                for file in self.storage.track_files().by_track(track.id).await? {
                    paths.push(PathBuf::from(file.path));
                }
            }
        }
        tracing::info!(
            album_ids = ?album_ids,
            files = paths.len(),
            "deleting album track files from disk"
        );
        cider_import::delete_from_library(level, roots, paths)
            .await
            .map_err(ImportError::from)
    }
}

/// REST surface: the `/api/artists` + album monitor/search/history operations.
#[async_trait]
impl ArtistLibrary for MusicCollaborators {
    async fn lookup(&self, query: &str) -> Result<Vec<ArtistMetadataSearchResult>, ImportError> {
        self.metadata
            .search_artist(query)
            .await
            .map_err(map_metadata_error)
    }

    async fn lookup_albums(
        &self,
        query: &str,
    ) -> Result<Vec<AlbumMetadataSearchResult>, ImportError> {
        self.metadata
            .search_release_group(query)
            .await
            .map_err(map_metadata_error)
    }

    async fn add(&self, request: &AddArtist, now: Timestamp) -> Result<Artist, ImportError> {
        self.add_artist(request, now).await
    }

    async fn add_to_artist(
        &self,
        artist_id: i64,
        release_group: &MbId,
    ) -> Result<Option<AlbumAddition>, ImportError> {
        let Some(artist) = self.storage.artists().by_id(artist_id).await? else {
            return Ok(None);
        };
        // Follows merges, so a held album is monitored with no MusicBrainz request.
        let addition = match self.storage.albums().holding(release_group).await? {
            Some(held) => {
                self.monitor_artists_album(&artist, held, release_group)
                    .await
            }
            None => self.add_credited_album(&artist, release_group).await,
        };
        addition.map(Some)
    }

    async fn monitor_studio_albums(&self, id: i64, named: u64) -> Result<Option<u64>, ImportError> {
        if self.storage.artists().by_id(id).await?.is_none() {
            return Ok(None);
        }
        match self
            .storage
            .albums()
            .monitor_studio_albums(id, named)
            .await?
        {
            StudioMonitoring::Monitored => {
                tracing::info!(
                    artist_id = id,
                    albums = named,
                    "music artist's lacking studio albums monitored",
                );
                Ok(Some(named))
            }
            StudioMonitoring::CountChanged { lacking } => {
                Err(ImportError::StudioAlbumsChanged { named, lacking })
            }
        }
    }

    async fn list(&self, filter: &ArtistListFilter) -> Result<Vec<Artist>, ImportError> {
        let artists = self.storage.artists().list().await?;
        Ok(artists
            .into_iter()
            .filter(|artist| filter.matches(artist))
            .collect())
    }

    async fn album_counts(&self, ids: &[i64]) -> Result<HashMap<i64, AlbumCounts>, ImportError> {
        self.storage
            .albums()
            .list_counts_for_artists(ids)
            .await
            .map_err(ImportError::from)
    }

    async fn album_cover_fallbacks(
        &self,
        ids: &[i64],
    ) -> Result<HashMap<i64, String>, ImportError> {
        self.storage
            .albums()
            .cover_fallbacks_for_artists(ids)
            .await
            .map_err(ImportError::from)
    }

    async fn detail(&self, id: i64) -> Result<Option<ArtistDetail>, ImportError> {
        let Some(artist) = self.storage.artists().by_id(id).await? else {
            return Ok(None);
        };
        let albums = self.storage.albums().by_artist(id).await?;
        let history = self
            .storage
            .track_history()
            .lines_by_artist(id, HISTORY_LINE_LIMIT, time::day_offset(Timestamp::now()))
            .await?;
        let album_ids: Vec<i64> = albums.iter().map(|album| album.id).collect();
        let album_facets = self
            .storage
            .albums()
            .list_track_facets_for_albums(&album_ids)
            .await?;
        let studio_albums_lacking = self.storage.albums().studio_albums_lacking(id).await?;
        Ok(Some(ArtistDetail {
            artist,
            albums,
            history,
            album_facets,
            studio_albums_lacking,
        }))
    }

    async fn album_detail(&self, album_id: i64) -> Result<Option<AlbumDetail>, ImportError> {
        let Some(album) = self.storage.albums().by_id(album_id).await? else {
            return Ok(None);
        };
        let Some(artist) = self.storage.artists().by_id(album.artist_id).await? else {
            return Ok(None);
        };
        let tracks = self.storage.tracks().by_album(album_id).await?;
        let tracks_with_files = self
            .storage
            .track_files()
            .album_track_ids_with_files(album_id)
            .await?;
        let facets = self
            .storage
            .albums()
            .list_track_facets_for_albums(&[album_id])
            .await?
            .get(&album_id)
            .copied()
            .unwrap_or_default();
        let files = self
            .storage
            .albums()
            .list_file_aggregates_for_albums(&[album_id])
            .await?
            .remove(&album_id)
            .unwrap_or_default();
        let edition_extras = self.storage.tracks().edition_extras(album_id).await?;
        let history = self
            .storage
            .track_history()
            .lines_by_album(
                album_id,
                HISTORY_LINE_LIMIT,
                time::day_offset(Timestamp::now()),
            )
            .await?;
        Ok(Some(AlbumDetail {
            album,
            facets,
            artist_id: artist.id,
            artist_name: artist.name,
            tracks,
            tracks_with_files,
            edition_extras,
            files,
            history,
        }))
    }

    async fn update(&self, id: i64, patch: &ArtistPatch) -> Result<Option<Artist>, ImportError> {
        if let Some(root_folder_id) = patch.root_folder_id {
            reference::require_root_folder(&self.storage, root_folder_id, MediaType::Music).await?;
        }
        if let Some(quality_profile_id) = patch.quality_profile_id {
            reference::require_quality_profile(&self.storage, quality_profile_id, MediaType::Music)
                .await?;
        }
        if let Some(metadata_profile_id) = patch.metadata_profile_id {
            self.require_metadata_profile(metadata_profile_id).await?;
        }
        let update = ArtistUpdate {
            monitored: patch.monitored,
            metadata_profile_id: patch.metadata_profile_id,
            quality_profile_id: patch.quality_profile_id,
            root_folder_id: patch.root_folder_id,
            path: None,
        };
        match self.storage.artists().update(id, &update).await? {
            None => Ok(None),
            Some(ArtistWrite::Applied(artist)) => Ok(Some(*artist)),
            Some(ArtistWrite::ProfileAllowsNone(profile)) => {
                Err(ImportError::ProfileAllowsNoRelease { profile })
            }
        }
    }

    async fn delete(&self, id: i64, delete_from_disk: bool) -> Result<(), ImportError> {
        // Albums / tracks / files / history cascade on the foreign keys; with
        // `delete_from_disk` every album's on-disk track files are removed first
        // (files-first-then-rows), then the artist row cascade drops the rows.
        // Absence is a clear not-found.
        if self.storage.artists().by_id(id).await?.is_none() {
            return Err(ImportError::ArtistNotFound { id });
        }
        if delete_from_disk {
            let album_ids: Vec<i64> = self
                .storage
                .albums()
                .by_artist(id)
                .await?
                .iter()
                .map(|album| album.id)
                .collect();
            self.remove_album_files_from_disk(TitleLevel::Artist, &album_ids)
                .await?;
        }
        self.storage
            .artists()
            .delete_by_operator(id)
            .await
            .map_err(ImportError::from)
    }

    async fn delete_album(&self, album_id: i64, delete_files: bool) -> Result<(), ImportError> {
        if self.storage.albums().by_id(album_id).await?.is_none() {
            return Err(ImportError::AlbumNotFound { id: album_id });
        }
        if delete_files {
            self.remove_album_files_from_disk(TitleLevel::Album, &[album_id])
                .await?;
        }
        self.storage
            .albums()
            .delete_by_operator(album_id)
            .await
            .map_err(ImportError::from)
    }

    async fn refresh_album(&self, album_id: i64) -> Result<AlbumRescanSummary, ImportError> {
        let _turn = self.adoptions.turn().await;
        cider_import::rescan_album(&self.storage, album_id, Timestamp::now()).await
    }

    async fn set_album_monitored(
        &self,
        artist_id: i64,
        album_id: i64,
        monitored: bool,
    ) -> Result<Option<Album>, ImportError> {
        if self.album_of(artist_id, album_id).await?.is_none() {
            return Ok(None);
        }
        self.storage
            .albums()
            .update(
                album_id,
                &cider_storage::AlbumUpdate {
                    monitored: Some(monitored),
                    ..cider_storage::AlbumUpdate::default()
                },
            )
            .await
            .map_err(ImportError::from)
    }

    async fn set_track_wanted(
        &self,
        artist_id: i64,
        album_id: i64,
        track_id: i64,
        wanted: bool,
    ) -> Result<TrackWantOutcome, ImportError> {
        let Some(album) = self.storage.albums().by_id(album_id).await? else {
            return Ok(TrackWantOutcome::NotFound);
        };
        let track = self.storage.tracks().by_id(track_id).await?;
        if album.artist_id != artist_id || track.is_none_or(|track| track.album_id != album_id) {
            return Ok(TrackWantOutcome::NotFound);
        }
        let extra = if wanted {
            EditionExtra::Wanted
        } else {
            EditionExtra::Optional
        };
        let changed = self
            .storage
            .tracks()
            .set_edition_extra(album_id, track_id, extra)
            .await?;
        Ok(if changed || wanted {
            TrackWantOutcome::Set
        } else {
            TrackWantOutcome::OnStandardEdition
        })
    }

    async fn search_album(
        &self,
        artist_id: i64,
        album_id: i64,
    ) -> Result<ReleaseSearchView, ImportError> {
        self.search_album_within(artist_id, album_id, SEARCH_MONITORED_BUDGET)
            .await
    }

    async fn search_artist(&self, artist_id: i64) -> Result<ReleaseSearchView, ImportError> {
        self.search_artist_ranked(artist_id, SEARCH_MONITORED_BUDGET)
            .await
    }

    async fn grab_album(
        &self,
        artist_id: i64,
        album_id: i64,
        release: &GrabRelease,
        origin: ReleaseOrigin,
        now: Timestamp,
    ) -> Result<Option<String>, ImportError> {
        let Some(album) = self.album_of(artist_id, album_id).await? else {
            return Ok(None);
        };
        let title = GrabTarget {
            kind: GrabTargetKind::Album,
            id: album.id,
        };
        acquire::shared::refuse_a_copy_downloading(&self.storage, &release.release_id, title)
            .await?;
        let external_id = self
            .search()
            .grab_album(release, album.id, origin, now.as_second())
            .await
            .map(|ack| ack.external_id.unwrap_or(ack.release_id))
            .map_err(acquire::map_search_error)?;
        record_and_announce_album_grab(&self.storage, &self.events, &album, &release.title, now)
            .await;
        Ok(Some(external_id))
    }

    async fn manual_import_downloads(
        &self,
        album_id: i64,
    ) -> Result<Vec<ManualImportDownload>, ImportError> {
        manual_import::downloads(self, album_id).await
    }

    async fn manual_import_files(
        &self,
        album_id: i64,
        grab_id: i64,
    ) -> Result<Vec<cider_import::music::DownloadFile>, ImportError> {
        manual_import::files(self, album_id, grab_id).await
    }

    async fn manual_import(
        &self,
        album_id: i64,
        grab_id: i64,
        mappings: &[cider_import::music::FileMapping],
        now: Timestamp,
    ) -> Result<Vec<cider_import::music::MappedFile>, ImportError> {
        manual_import::import(self, album_id, grab_id, mappings, now).await
    }

    async fn history(&self, artist_id: i64) -> Result<Vec<TrackHistory>, ImportError> {
        if self.storage.artists().by_id(artist_id).await?.is_none() {
            return Err(ImportError::ArtistNotFound { id: artist_id });
        }
        self.artist_history_rows(artist_id).await
    }

    async fn fill_tracklists(&self, id: i64, now: Timestamp) -> Result<(), ImportError> {
        refresh::refresh_artist_tracks(&self.storage, &*self.metadata, id, now)
            .await
            .map_err(ImportError::from)
    }

    async fn search_missing(
        &self,
        id: i64,
        now: Timestamp,
    ) -> Result<Option<cider_api::SearchMissingSummary>, ImportError> {
        let Some(artist) = self.storage.artists().by_id(id).await? else {
            return Ok(None);
        };
        let clients = self.search_missing_router().await?;
        Ok(Some(
            rss::search_artist_missing_now(self, &clients, &artist, now).await,
        ))
    }

    async fn search_album_missing(
        &self,
        album_id: i64,
        now: Timestamp,
    ) -> Result<Option<cider_api::SearchMissingSummary>, ImportError> {
        let Some(album) = self.storage.albums().by_id(album_id).await? else {
            return Ok(None);
        };
        let Some(artist) = self.storage.artists().by_id(album.artist_id).await? else {
            return Ok(None);
        };
        let clients = self.search_missing_router().await?;
        Ok(Some(
            rss::search_album_missing_now(self, &clients, &artist, album_id, now).await,
        ))
    }
}

impl MusicCollaborators {
    async fn search_missing_router(&self) -> Result<Arc<dyn ClientRouter>, ImportError> {
        let clients = Arc::new(StoredClients::new(
            self.storage.clone(),
            self.adapter_cache.clone(),
        ));
        acquire::shared::egress_gate(&clients, &MUSIC_TRANSPORTS).await?;
        Ok(clients)
    }

    // Storage exposes history per track, so the artist's albums → tracks are walked and the rows merged into one `created_at`-descending stream.
    async fn artist_history_rows(&self, artist_id: i64) -> Result<Vec<TrackHistory>, ImportError> {
        let albums = self.storage.albums().by_artist(artist_id).await?;
        let mut rows: Vec<TrackHistory> = Vec::new();
        for album in albums {
            let tracks = self.storage.tracks().by_album(album.id).await?;
            for track in tracks {
                rows.extend(self.storage.track_history().by_track(track.id).await?);
            }
        }
        rows.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| b.id.cmp(&a.id))
        });
        Ok(rows)
    }
}

const HISTORY_LINE_LIMIT: u32 = 20;

// Never the composed query text — an operator's free-text words are not a library title, and an album called *Interviews* must not be dropped as an interview.
fn album_target(artist: &str, album: &str) -> SearchTarget {
    SearchTarget::for_library([artist.to_owned(), album.to_owned()])
}

fn artist_target(artist: &str) -> SearchTarget {
    SearchTarget::for_library([artist.to_owned()])
}

// Each folded to its scene form so a library artist/album carrying scene-hostile punctuation becomes the form the torrent and Usenet indexers key on; Soulseek is asked in its own spelling.
fn album_query(artist_name: &str, album_title: &str) -> String {
    format!(
        "{} {}",
        cider_core::clean_title(artist_name),
        cider_core::clean_title(album_title)
    )
}

// Just the cleaned artist name, so a discography/pack release (which carries no album title) is surfaced when the album-scoped `album_query` returns nothing.
fn artist_query(artist_name: &str) -> String {
    cider_core::clean_title(artist_name)
}

fn unresolved_artist(mb_id: &MbId, err: MetadataError) -> Result<ArtistAdd, Unanswered> {
    tracing::warn!(
        artist = mb_id.as_str(),
        error = %err,
        "music artist add could not look the artist up",
    );
    Unanswered::of(MediaType::Music, err).map_or(Ok(ArtistAdd::Unknown), Err)
}

fn new_artist(request: &AddArtist, metadata: ArtistMetadata, now: Timestamp) -> NewArtist {
    NewArtist {
        mb_id: Some(request.mb_id.clone()),
        name: metadata.name.clone(),
        sort_name: metadata.sort_name.unwrap_or(metadata.name),
        country: metadata.country,
        genres: metadata.genres,
        metadata_profile_id: request.metadata_profile_id,
        quality_profile_id: request.quality_profile_id,
        root_folder_id: request.root_folder_id,
        path: None,
        added_at: now,
    }
}

fn held_by_another_artist(release_group: &MbId) -> ImportError {
    ImportError::ReleaseGroupHeldByAnotherArtist {
        release_group: release_group.as_str().to_owned(),
    }
}

fn new_album(artist_id: i64, album: AlbumMetadata, monitored: bool) -> NewAlbum {
    NewAlbum {
        artist_id,
        mb_id: Some(album.mb_id),
        title: album.title,
        release_type: album.release_type,
        released_at: album.year.and_then(year_to_datetime),
        monitored,
    }
}

// MusicBrainz release groups carry only a year on this transfer type; the precise release date is not modelled, so the first of the year is the stable representative.
fn year_to_datetime(year: u16) -> Option<Timestamp> {
    i16::try_from(year)
        .ok()
        .and_then(|year| civil::Date::new(year, 1, 1).ok())
        .and_then(|date| date.to_zoned(TimeZone::UTC).ok())
        .map(|date| date.timestamp())
}

// Here, not in the API layer: only the composition root may name cider-metadata.
fn map_metadata_error(err: cider_metadata::MetadataError) -> ImportError {
    use cider_metadata::MetadataError as E;
    match err {
        E::RateLimited => ImportError::ProviderRateLimited,
        E::NotFound => ImportError::MetadataNotFound {
            query: "musicbrainz lookup returned no match".to_owned(),
        },
        E::TooManyReleaseGroups { listed, limit } => {
            ImportError::TooManyReleaseGroups { listed, limit }
        }
        other @ (E::AuthFailed { .. }
        | E::Malformed { .. }
        | E::Unreachable { .. }
        | E::Other { .. }) => ImportError::Metadata(other),
    }
}

// Fully qualified to disambiguate the two identically named `ArtistEnrichment` types.
fn to_storage_enrichment(
    enrichment: cider_metadata::wikimedia::ArtistEnrichment,
) -> cider_storage::repo::ArtistEnrichment {
    cider_storage::repo::ArtistEnrichment {
        image_url: enrichment.image_url,
        bio: enrichment.bio,
        bio_source_url: enrichment.bio_source_url,
    }
}

// A grab is made once its `grab_history` row lands: that row gates the album.
// The per-track `Grabbed` rows and the grab's event gate nothing, so one that
// cannot be written or published is logged and the grab stands.
async fn record_and_announce_album_grab(
    storage: &Storage,
    events: &EventBus,
    album: &Album,
    release_title: &str,
    now: Timestamp,
) {
    record_grabbed_tracks(storage, album.id, release_title, now).await;
    match storage.artists().by_id(album.artist_id).await {
        Ok(Some(artist)) => {
            let tier = cider_parser::parse(release_title).quality_tier();
            let event = Event::AlbumGrabbed(AlbumGrabbed {
                album_id: album.id,
                album: album.title.clone(),
                artist_id: artist.id,
                artist: artist.name,
                release_group_mbid: album.mb_id.as_ref().map(|id| id.as_str().to_owned()),
                release_name: release_title.to_owned(),
                quality: tier.is_classified().then_some(tier),
            });
            if let Err(err) = events.publish(event) {
                tracing::warn!(album_id = album.id, error = ?err, "music grab could not publish AlbumGrabbed");
            }
        }
        Ok(None) => {}
        Err(err) => {
            tracing::warn!(album_id = album.id, error = %err, "music grab could not read the album's artist to announce the grab; the grab stands");
        }
    }
}

async fn record_grabbed_tracks(
    storage: &Storage,
    album_id: i64,
    release_title: &str,
    now: Timestamp,
) {
    let tracks = match storage.tracks().by_album(album_id).await {
        Ok(tracks) => tracks,
        Err(err) => {
            tracing::warn!(album_id, error = %err, "music grab could not read the album's tracks to record the grab on them; the grab stands");
            return;
        }
    };
    for track in &tracks {
        if let Err(err) = record_grabbed(storage, track.id, release_title, now).await {
            tracing::warn!(album_id, track_id = track.id, error = %err, "music grab could not record the grab on a track; the grab stands");
        }
    }
}

async fn record_grabbed(
    storage: &Storage,
    track_id: i64,
    release_title: &str,
    now: Timestamp,
) -> Result<(), StorageError> {
    storage
        .track_history()
        .insert(&NewTrackHistory {
            track_id,
            kind: TrackHistoryKind::Grabbed,
            release_title: Some(release_title.to_owned()),
            created_at: now,
        })
        .await
        .map(|_row| ())
}

// The grab registration the push holds ends here, before the caller records what the grab covers.
async fn push_music_release(
    search: &SearchService<'_>,
    clients: &dyn ClientRouter,
    release: &ReleaseView,
    target: PushTarget,
    now: Timestamp,
) -> Result<(), ImportError> {
    search
        .push_release(
            PushRequest {
                release: &GrabRelease::from(release),
                fetch_by_label: false,
                target,
                by: GrabbedBy::Cider,
                hint: None,
                nzb: release.nzb.clone(),
            },
            clients,
            now.as_second(),
        )
        .await
        .map(|_pushed| ())
        .map_err(acquire::map_push_error)
}

#[cfg(test)]
mod test;
