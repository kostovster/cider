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
    let Some(provider) = crate::movies::build_musicbrainz(&config.metadata.music)? else {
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
        match crate::movies::build_wikimedia(&config.metadata.music) {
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
            notifiers: crate::movies::media_servers(plex, jellyfin),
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
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use jiff::civil;
    use jiff::tz::TimeZone;

    use std::collections::{BTreeMap, BTreeSet};

    use jiff::Timestamp;
    use tempfile::TempDir;

    use cider_common::base_url::BaseUrl;
    use cider_common::settings_validation::EgressPolicy;
    use cider_core::{
        Album, AlbumMetadata, ArtistMetadata, GrabStatus, MbId, MediaType, MetadataProfileKind,
        QualityProfile, QualityTier, ReleaseType, TrackerKind,
    };
    use cider_download::DownloadClientKind;
    use cider_events::{
        BusConfig, EventBus, LibraryChange, LibraryChangeAction, NoopLibraryPublisher,
    };
    use cider_http::retry::RetryPolicy;
    use cider_metadata::musicbrainz::{MusicBrainzConfig, MusicBrainzProvider};
    use cider_storage::test_util::{self, Placement, TestStorage, at, storage};
    use cider_storage::{
        BlocklistKind, MatcherVersion, NewAlbum, NewArtist, NewMetadataProfile, NewTrack,
        NewTrackFile, Storage, StorageError,
    };
    use cider_test_support::{
        FakeEnrichmentSource, FakeFailure, FakeMusicMetadataProvider, media_files,
    };

    use cider_search::{AdapterCache, GrabRelease, ReleaseOrigin};

    use super::{AlbumAdd, MusicCollaborators, map_metadata_error};
    use crate::acquire::shared::test::{SOULSEEK_URL, seed_client};
    use crate::library_publisher::test::RecordingLibrary;
    use cider_api::music_routes::port::{AddArtist, AlbumAddition, ArtistLibrary, ArtistPatch};
    use cider_import::ImportError;
    use cider_test_support::fake_music_metadata::MusicCall;
    use std::sync::Arc;
    use std::time::Duration;

    use serde_json::{Value, json};

    pub(in crate::music) const ARTIST_MBID: &str = "83d91898-7763-47d7-b03b-b92132375c47";

    pub(in crate::music) fn quiet_bus() -> (Arc<EventBus>, tokio::task::JoinHandle<()>) {
        let (bus, dispatcher) = crate::acquire::test_support::quiet_bus();
        (Arc::new(bus), dispatcher)
    }

    pub(in crate::music) fn music_quality_profile() -> QualityProfile {
        QualityProfile {
            upgrade_allowed: false,
            ..test_util::quality_profile(
                "Music HQ",
                MediaType::Music,
                &[QualityTier::Flac],
                QualityTier::Flac,
            )
        }
    }

    #[test]
    fn album_query_cleans_scene_hostile_punctuation() {
        assert_eq!(
            "Guns N Roses Appetite for Destruction",
            super::album_query("Guns N' Roses", "Appetite for Destruction"),
        );
        assert_eq!(
            "The Beatles Sgt Peppers Lonely Hearts Club Band",
            super::album_query("The Beatles", "Sgt. Pepper's Lonely Hearts Club Band"),
        );
    }

    fn album_meta(suffix: &str, title: &str, release_type: ReleaseType) -> AlbumMetadata {
        AlbumMetadata {
            mb_id: MbId::try_from(format!("00000000-0000-0000-0000-0000000000{suffix}"))
                .expect("rg mbid"),
            title: title.to_owned(),
            release_type,
            year: Some(1977),
        }
    }

    // The metadata profiles come from the migrations.
    pub(in crate::music) async fn seeded_storage() -> (Storage, i64, i64, TempDir) {
        let TestStorage { storage, dir } = storage().await;
        let Placement {
            root_folder_id,
            quality_profile_id,
        } = Placement::seed(&storage, "/music", music_quality_profile()).await;
        (storage, root_folder_id, quality_profile_id, dir)
    }

    pub(in crate::music) fn fake_provider() -> FakeMusicMetadataProvider {
        let mb_id = MbId::try_from(ARTIST_MBID).expect("artist mbid");
        FakeMusicMetadataProvider::new()
            .with_artist(ArtistMetadata {
                mb_id: mb_id.clone(),
                name: "Pink Floyd".to_owned(),
                sort_name: Some("Pink Floyd".to_owned()),
                disambiguation: None,
                country: Some("GB".to_owned()),
                genres: vec!["progressive rock".to_owned(), "psychedelic rock".to_owned()],
                wikidata_qid: None,
            })
            .with_release_groups(
                &mb_id,
                vec![
                    album_meta("01", "Animals", ReleaseType::Album),
                    album_meta("02", "An EP", ReleaseType::Ep),
                    album_meta("03", "A Single", ReleaseType::Single),
                    album_meta("04", "A Comp", ReleaseType::Compilation),
                ],
            )
    }

    pub(in crate::music) async fn custom_profile(
        storage: &Storage,
        kind: MetadataProfileKind,
        allowed: Vec<ReleaseType>,
    ) -> i64 {
        storage
            .metadata_profiles()
            .create(&NewMetadataProfile {
                name: "Custom".to_owned(),
                kind,
                allowed_release_types: allowed,
                created_at: at(1),
            })
            .await
            .expect("profile")
            .id
    }

    fn add_request(
        storage: &Storage,
        root_id: i64,
        quality_id: i64,
        metadata_profile_id: i64,
    ) -> (MusicCollaborators, AddArtist) {
        let (bus, _disp) = quiet_bus();
        let collaborators = collaborators_with(
            storage,
            fake_provider(),
            bus,
            cider_search::AdapterCache::default(),
        );
        let request = AddArtist {
            mb_id: MbId::try_from(ARTIST_MBID).expect("mbid"),
            root_folder_id: root_id,
            quality_profile_id: quality_id,
            metadata_profile_id,
            monitored: true,
            release_group: None,
        };
        (collaborators, request)
    }

    const ENRICH_QID: &str = "Q11649";

    enum EnrichOutcome {
        Data(cider_metadata::wikimedia::ArtistEnrichment),
        Absent,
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

    // The QID makes the add path enrich; the discography is not under test here.
    fn provider_with_qid() -> FakeMusicMetadataProvider {
        FakeMusicMetadataProvider::new().with_artist(ArtistMetadata {
            mb_id: MbId::try_from(ARTIST_MBID).expect("artist mbid"),
            name: "Pink Floyd".to_owned(),
            sort_name: Some("Pink Floyd".to_owned()),
            disambiguation: None,
            country: Some("GB".to_owned()),
            genres: Vec::new(),
            wikidata_qid: Some(ENRICH_QID.to_owned()),
        })
    }

    fn enriched_add_request(
        storage: &Storage,
        root_id: i64,
        quality_id: i64,
        metadata_profile_id: i64,
        outcome: EnrichOutcome,
    ) -> (MusicCollaborators, AddArtist) {
        let (bus, _disp) = quiet_bus();
        let collaborators = collaborators_with(
            storage,
            provider_with_qid(),
            bus,
            cider_search::AdapterCache::default(),
        )
        .with_enrichment(Box::new(enrichment_fake(outcome)));
        let request = AddArtist {
            mb_id: MbId::try_from(ARTIST_MBID).expect("mbid"),
            root_folder_id: root_id,
            quality_profile_id: quality_id,
            metadata_profile_id,
            monitored: true,
            release_group: None,
        };
        (collaborators, request)
    }

    fn full_enrichment() -> cider_metadata::wikimedia::ArtistEnrichment {
        cider_metadata::wikimedia::ArtistEnrichment {
            image_url: Some(
                "https://commons.wikimedia.org/wiki/Special:FilePath/x.png?width=344".to_owned(),
            ),
            bio: Some("An English rock band.".to_owned()),
            bio_source_url: Some("https://en.wikipedia.org/wiki/Pink_Floyd".to_owned()),
        }
    }

    async fn standard_profile(storage: &Storage) -> i64 {
        custom_profile(
            storage,
            MetadataProfileKind::Standard,
            vec![ReleaseType::Album],
        )
        .await
    }

    // Add-time enrichment success: the resolved image/bio is persisted and the
    // artist's metadata_checked_at is stamped (it clears the candidate gate).
    #[tokio::test]
    async fn add_persists_enrichment_on_success() {
        let (storage, root_id, quality_id, _dir) = seeded_storage().await;
        let profile_id = standard_profile(&storage).await;
        let (collaborators, request) = enriched_add_request(
            &storage,
            root_id,
            quality_id,
            profile_id,
            EnrichOutcome::Data(full_enrichment()),
        );

        let artist = collaborators.add(&request, at(5_000)).await.expect("add");

        let stored = storage
            .artists()
            .by_id(artist.id)
            .await
            .expect("query")
            .expect("artist");
        assert_eq!(full_enrichment().image_url, stored.image_url);
        assert_eq!(full_enrichment().bio, stored.bio);
        assert_eq!(full_enrichment().bio_source_url, stored.bio_source_url);
        let candidate = storage
            .artists()
            .list_needing_enrichment()
            .await
            .expect("candidates")
            .into_iter()
            .any(|c| c.id == artist.id);
        assert!(
            !candidate,
            "a stamped artist is not an enrichment candidate"
        );
        storage.close().await;
    }

    // Add-time absence: a completed lookup with no data still stamps, so the
    // artist is not retried, and the columns stay NULL.
    #[tokio::test]
    async fn add_stamps_absence_when_enrichment_finds_nothing() {
        let (storage, root_id, quality_id, _dir) = seeded_storage().await;
        let profile_id = standard_profile(&storage).await;
        let (collaborators, request) = enriched_add_request(
            &storage,
            root_id,
            quality_id,
            profile_id,
            EnrichOutcome::Absent,
        );

        let artist = collaborators.add(&request, at(5_000)).await.expect("add");

        let stored = storage
            .artists()
            .by_id(artist.id)
            .await
            .expect("query")
            .expect("artist");
        assert_eq!(None, stored.image_url);
        assert_eq!(None, stored.bio);
        let candidate = storage
            .artists()
            .list_needing_enrichment()
            .await
            .expect("candidates")
            .into_iter()
            .any(|c| c.id == artist.id);
        assert!(!candidate, "an absence stamp clears the candidate gate");
        storage.close().await;
    }

    // Add-time transport error: the artist is still created, its enrichment
    // columns stay NULL, and it remains an enrichment candidate (a later refresh
    // retries). Enrichment never fails the add.
    #[tokio::test]
    async fn add_survives_enrichment_transport_error() {
        let (storage, root_id, quality_id, _dir) = seeded_storage().await;
        let profile_id = standard_profile(&storage).await;
        let (collaborators, request) = enriched_add_request(
            &storage,
            root_id,
            quality_id,
            profile_id,
            EnrichOutcome::Transport,
        );

        let artist = collaborators
            .add(&request, at(5_000))
            .await
            .expect("add still succeeds despite an enrichment transport error");

        let stored = storage
            .artists()
            .by_id(artist.id)
            .await
            .expect("query")
            .expect("artist");
        assert_eq!(
            None, stored.image_url,
            "nothing persisted on transport error"
        );
        let candidate = storage
            .artists()
            .list_needing_enrichment()
            .await
            .expect("candidates")
            .into_iter()
            .any(|c| c.id == artist.id);
        assert!(
            candidate,
            "a transport error leaves the artist a candidate to retry"
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn add_with_album_ep_profile_monitors_only_album_and_ep() {
        // A profile allowing Album + EP (the "Standard → Album+EP, not Singles"
        // intent, expressed via the allowed set the policy reads). The Single +
        // Compilation albums are persisted but UNMONITORED.
        let (storage, root_id, quality_id, _dir) = seeded_storage().await;
        let profile_id = custom_profile(
            &storage,
            MetadataProfileKind::Standard,
            vec![ReleaseType::Album, ReleaseType::Ep],
        )
        .await;
        let (collaborators, request) = add_request(&storage, root_id, quality_id, profile_id);
        let artist = collaborators
            .add(&request, Timestamp::now())
            .await
            .expect("add");
        assert_eq!(
            Some("GB".to_owned()),
            artist.country,
            "the add pipeline persists the provider's country",
        );
        assert_eq!(
            vec!["progressive rock".to_owned(), "psychedelic rock".to_owned()],
            artist.genres,
            "the add pipeline persists the provider's genres",
        );

        let albums = storage.albums().by_artist(artist.id).await.expect("albums");
        assert_eq!(4, albums.len(), "every release group is persisted");
        let monitored: BTreeSet<ReleaseType> = albums
            .iter()
            .filter(|a| a.monitored)
            .map(|a| a.release_type)
            .collect();
        assert_eq!(
            BTreeSet::from([ReleaseType::Album, ReleaseType::Ep]),
            monitored,
            "only Album + EP are monitored under the Album+EP profile",
        );
        storage.close().await;
    }

    // An explicit `monitored: false` on add overrides the profile: even under an
    // Album+EP profile no album is monitored.
    #[tokio::test]
    async fn add_with_monitored_false_leaves_every_album_unmonitored() {
        let (storage, root_id, quality_id, _dir) = seeded_storage().await;
        let profile_id = custom_profile(
            &storage,
            MetadataProfileKind::Standard,
            vec![ReleaseType::Album, ReleaseType::Ep],
        )
        .await;
        let (collaborators, mut request) = add_request(&storage, root_id, quality_id, profile_id);
        request.monitored = false;
        let artist = collaborators
            .add(&request, Timestamp::now())
            .await
            .expect("add");

        let albums = storage.albums().by_artist(artist.id).await.expect("albums");
        assert_eq!(4, albums.len(), "every release group is still persisted");
        assert!(
            albums.iter().all(|a| !a.monitored),
            "monitored:false monitors zero albums despite the permissive profile",
        );
        assert!(
            !artist.monitored,
            "an artist with zero monitored albums is derived-unmonitored",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn add_with_compilations_profile_additionally_monitors_compilation() {
        let (storage, root_id, quality_id, _dir) = seeded_storage().await;
        let profile_id = custom_profile(
            &storage,
            MetadataProfileKind::Compilations,
            vec![
                ReleaseType::Album,
                ReleaseType::Ep,
                ReleaseType::Compilation,
            ],
        )
        .await;
        let (collaborators, request) = add_request(&storage, root_id, quality_id, profile_id);
        let artist = collaborators
            .add(&request, Timestamp::now())
            .await
            .expect("add");

        let albums = storage.albums().by_artist(artist.id).await.expect("albums");
        let monitored: BTreeSet<ReleaseType> = albums
            .iter()
            .filter(|a| a.monitored)
            .map(|a| a.release_type)
            .collect();
        assert!(
            monitored.contains(&ReleaseType::Compilation),
            "the Compilations profile monitors compilation releases",
        );
        assert!(
            !monitored.contains(&ReleaseType::Single),
            "Single is not in the allowed set, so it stays unmonitored",
        );
        storage.close().await;
    }

    async fn monitored_release_types(storage: &Storage, artist_id: i64) -> BTreeSet<ReleaseType> {
        storage
            .albums()
            .by_artist(artist_id)
            .await
            .expect("albums")
            .into_iter()
            .filter(|album| album.monitored)
            .map(|album| album.release_type)
            .collect()
    }

    async fn default_profile(storage: &Storage) -> i64 {
        storage
            .metadata_profiles()
            .default_profile()
            .await
            .expect("the default profile")
            .id
    }

    #[tokio::test]
    async fn add_on_the_default_profile_monitors_only_albums() {
        let (storage, root_id, quality_id, _dir) = seeded_storage().await;
        let default = default_profile(&storage).await;
        let (collaborators, request) = add_request(&storage, root_id, quality_id, default);

        let artist = collaborators
            .add(&request, Timestamp::now())
            .await
            .expect("add");

        assert_eq!(
            (default, BTreeSet::from([ReleaseType::Album])),
            (
                artist.metadata_profile_id,
                monitored_release_types(&storage, artist.id).await
            ),
            "an add on the default profile monitors the artist's albums alone",
        );
        storage.close().await;
    }

    async fn monitoring_by_release_group(
        storage: &Storage,
        artist_id: i64,
    ) -> BTreeMap<String, bool> {
        albums_of(storage, artist_id)
            .await
            .into_iter()
            .filter_map(|album| {
                album
                    .mb_id
                    .map(|mb_id| (mb_id.as_str().to_owned(), album.monitored))
            })
            .collect()
    }

    #[tokio::test]
    async fn add_with_a_picked_release_monitors_only_it() {
        let (storage, root_id, quality_id, _dir) = seeded_storage().await;
        let default = default_profile(&storage).await;
        let (collaborators, mut request) = add_request(&storage, root_id, quality_id, default);
        request.release_group = Some(album_meta("02", "An EP", ReleaseType::Ep).mb_id);

        let artist = collaborators
            .add(&request, Timestamp::now())
            .await
            .expect("add");

        assert_eq!(
            BTreeMap::from([
                ("00000000-0000-0000-0000-000000000001".to_owned(), false),
                ("00000000-0000-0000-0000-000000000002".to_owned(), true),
                ("00000000-0000-0000-0000-000000000003".to_owned(), false),
                ("00000000-0000-0000-0000-000000000004".to_owned(), false),
            ]),
            monitoring_by_release_group(&storage, artist.id).await,
            "the picked EP alone is monitored; the album the profile allows is stored beside \
             it, unmonitored",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn add_with_a_picked_release_and_monitored_false_monitors_nothing() {
        let (storage, root_id, quality_id, _dir) = seeded_storage().await;
        let default = default_profile(&storage).await;
        let (collaborators, mut request) = add_request(&storage, root_id, quality_id, default);
        request.release_group = Some(album_meta("02", "An EP", ReleaseType::Ep).mb_id);
        request.monitored = false;

        let artist = collaborators
            .add(&request, Timestamp::now())
            .await
            .expect("add");

        assert_eq!(
            (4, BTreeSet::new()),
            (
                albums_of(&storage, artist.id).await.len(),
                monitored_release_types(&storage, artist.id).await,
            ),
            "the whole discography is stored and nothing of it monitored, the pick included",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn add_naming_a_release_group_the_artist_does_not_list_adds_nothing() {
        let (storage, root_id, quality_id, _dir) = seeded_storage().await;
        let default = default_profile(&storage).await;
        let (collaborators, mut request) = add_request(&storage, root_id, quality_id, default);
        request.release_group = Some(album_meta("99", "Not listed", ReleaseType::Ep).mb_id);

        let err = collaborators
            .add(&request, Timestamp::now())
            .await
            .expect_err("a release group the artist does not list is refused");

        assert!(
            matches!(err, ImportError::ReleaseGroupNotListed { .. }),
            "the add answers the release group is not listed, got {err:?}",
        );
        assert!(
            storage.artists().list().await.expect("artists").is_empty(),
            "nothing is added",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn add_whose_picked_release_another_artist_holds_is_refused_and_adds_nothing() {
        let (storage, root_id, quality_id, _dir) = seeded_storage().await;
        let default = default_profile(&storage).await;
        let ep = album_meta("02", "An EP", ReleaseType::Ep);
        let other = storage
            .artists()
            .create(&NewArtist {
                mb_id: Some(MbId::try_from("a0000000-0000-4000-8000-0000000000ff").expect("mbid")),
                ..test_util::new_artist(
                    "Another Artist",
                    Placement {
                        root_folder_id: root_id,
                        quality_profile_id: quality_id,
                    },
                    default,
                )
            })
            .await
            .expect("the other artist")
            .id;
        storage
            .albums()
            .create(&NewAlbum {
                artist_id: other,
                mb_id: Some(ep.mb_id.clone()),
                title: ep.title.clone(),
                release_type: ReleaseType::Ep,
                released_at: None,
                monitored: false,
            })
            .await
            .expect("the other artist's EP");
        let (collaborators, mut request) = add_request(&storage, root_id, quality_id, default);
        request.release_group = Some(ep.mb_id.clone());

        let refusal = collaborators.add(&request, Timestamp::now()).await;

        let artists: Vec<i64> = storage
            .artists()
            .list()
            .await
            .expect("artists")
            .into_iter()
            .map(|artist| artist.id)
            .collect();
        assert_eq!(
            (
                true,
                vec![other],
                BTreeMap::from([(ep.mb_id.as_str().to_owned(), false)]),
            ),
            (
                matches!(
                    refusal,
                    Err(ImportError::ReleaseGroupHeldByAnotherArtist { ref release_group })
                        if release_group == ep.mb_id.as_str()
                ),
                artists,
                monitoring_by_release_group(&storage, other).await,
            ),
            "the add names the pick another artist holds and adds no artist; that artist's EP \
             stays as it was, got {refusal:?}",
        );
        storage.close().await;
    }

    async fn stored_artist(storage: &Storage, root_id: i64, quality_id: i64, profile: i64) -> i64 {
        let (collaborators, mut request) = add_request(storage, root_id, quality_id, profile);
        request.monitored = false;
        collaborators
            .add(&request, Timestamp::now())
            .await
            .expect("add")
            .id
    }

    fn patching(storage: &Storage) -> MusicCollaborators {
        add_request(storage, 0, 0, 0).0
    }

    #[tokio::test]
    async fn a_patch_naming_a_profile_and_monitored_applies_the_profile_first() {
        let (storage, root_id, quality_id, _dir) = seeded_storage().await;
        let artist_id = stored_artist(&storage, root_id, quality_id, 2).await;
        let default = default_profile(&storage).await;

        let patched = patching(&storage)
            .update(
                artist_id,
                &ArtistPatch {
                    monitored: Some(true),
                    metadata_profile_id: Some(default),
                    ..ArtistPatch::default()
                },
            )
            .await
            .expect("patch")
            .expect("the artist");

        assert_eq!(
            (default, true, BTreeSet::from([ReleaseType::Album])),
            (
                patched.metadata_profile_id,
                patched.monitored,
                monitored_release_types(&storage, artist_id).await
            ),
            "the artist on None moves to Albums only, then monitors its album alone",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn monitoring_an_artist_its_profile_allows_nothing_of_is_refused_by_name() {
        let (storage, root_id, quality_id, _dir) = seeded_storage().await;
        let artist_id = stored_artist(&storage, root_id, quality_id, 2).await;

        let err = patching(&storage)
            .update(
                artist_id,
                &ArtistPatch {
                    monitored: Some(true),
                    ..ArtistPatch::default()
                },
            )
            .await
            .expect_err("monitoring an artist on None is refused");

        assert_eq!(
            (
                "the metadata profile \"None\" allows none of the albums this artist's \
                 discography lists, so none was monitored; give the artist a profile that \
                 allows them, or monitor an album on its own"
                    .to_owned(),
                BTreeSet::new(),
            ),
            (
                err.to_string(),
                monitored_release_types(&storage, artist_id).await
            ),
            "the refusal names the profile and nothing is monitored",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn add_with_seeded_none_profile_monitors_zero_albums() {
        // The seeded "None" profile (id 2) has an empty allowed set → the artist
        // row lands with every album UNMONITORED.
        let (storage, root_id, quality_id, _dir) = seeded_storage().await;
        let none_profile_id = 2;
        // Confirm the seed is the empty-allowed None profile.
        let seeded = storage
            .metadata_profiles()
            .by_id(none_profile_id)
            .await
            .expect("by_id")
            .expect("seeded none profile");
        assert_eq!(MetadataProfileKind::None, seeded.kind);
        assert!(seeded.allowed_release_types.is_empty());

        let (collaborators, request) = add_request(&storage, root_id, quality_id, none_profile_id);
        let artist = collaborators
            .add(&request, Timestamp::now())
            .await
            .expect("add");

        let albums = storage.albums().by_artist(artist.id).await.expect("albums");
        assert_eq!(4, albums.len(), "the artist row + albums still land");
        assert!(
            albums.iter().all(|a| !a.monitored),
            "the None profile monitors zero albums (manual-only)",
        );
        // An artist's monitored flag derives from its albums: the add asked for
        // monitored, but the None profile monitors none, so the artist reads
        // unmonitored.
        assert!(
            !artist.monitored,
            "an artist with zero monitored albums is derived-unmonitored",
        );
        for album in &albums {
            let tracks = storage.tracks().by_album(album.id).await.expect("tracks");
            assert!(
                tracks.is_empty(),
                "tracks are NOT populated at add time (lazy); a backlog fan-out never ran",
            );
        }
        storage.close().await;
    }

    #[tokio::test]
    async fn add_with_unconfigured_root_folder_is_invalid_reference() {
        let (storage, _root_id, quality_id, _dir) = seeded_storage().await;
        let (collaborators, mut request) = add_request(&storage, 999, quality_id, 1);
        request.root_folder_id = 999;
        let err = collaborators
            .add(&request, Timestamp::now())
            .await
            .expect_err("a missing root folder is rejected");
        assert!(matches!(err, ImportError::InvalidReference { .. }));
        storage.close().await;
    }

    #[tokio::test]
    async fn album_ops_reject_a_wrong_artist_path() {
        // An album addressed under the wrong artist id is a clean not-found for
        // the monitor toggle (None) and a not-found error for the search — never a
        // cross-artist mutation.
        use cider_api::music_routes::port::ArtistLibrary;
        let (storage, root_id, quality_id, _dir) = seeded_storage().await;
        let (collaborators, request) = add_request(&storage, root_id, quality_id, 1);
        let artist = collaborators
            .add(&request, Timestamp::now())
            .await
            .expect("add");
        let albums = storage.albums().by_artist(artist.id).await.expect("albums");
        let album_id = albums.first().expect("at least one album").id;
        let wrong_artist_id = artist.id + 999;

        // Monitor toggle under the wrong artist → None (handler maps to 404).
        let toggled = collaborators
            .set_album_monitored(wrong_artist_id, album_id, false)
            .await
            .expect("toggle ok");
        assert!(
            toggled.is_none(),
            "an album under the wrong artist must not be toggled",
        );
        let err = collaborators
            .search_album(wrong_artist_id, album_id)
            .await
            .expect_err("wrong-artist search is rejected");
        assert!(matches!(err, ImportError::AlbumNotFound { .. }));
        storage.close().await;
    }

    #[tokio::test]
    async fn set_track_wanted_changes_only_a_marked_track_of_the_addressed_album() {
        use cider_api::music_routes::port::{ArtistLibrary, TrackWantOutcome};
        let (storage, root_id, quality_id, _dir) = seeded_storage().await;
        let (collaborators, request) = add_request(&storage, root_id, quality_id, 1);
        let artist = collaborators
            .add(&request, Timestamp::now())
            .await
            .expect("add");
        let album_id = storage.albums().by_artist(artist.id).await.expect("albums")[0].id;
        let mut track_ids = Vec::new();
        for (number, title) in [(1, "Standard"), (2, "Bonus")] {
            track_ids.push(
                storage
                    .tracks()
                    .create(&cider_storage::NewTrack {
                        album_id,
                        mb_id: None,
                        disc_number: 1,
                        track_number: number,
                        title: title.to_owned(),
                        duration_ms: None,
                    })
                    .await
                    .expect("track")
                    .id,
            );
        }
        storage
            .tracks()
            .mark_edition_extras(album_id, &[track_ids[1]], Timestamp::now())
            .await
            .expect("mark the bonus optional");

        let outcomes = [
            collaborators
                .set_track_wanted(artist.id + 999, album_id, track_ids[1], true)
                .await
                .expect("wrong artist"),
            collaborators
                .set_track_wanted(artist.id, album_id, track_ids[0], false)
                .await
                .expect("standard track"),
            collaborators
                .set_track_wanted(artist.id, album_id, track_ids[1], true)
                .await
                .expect("bonus track"),
        ];
        let after_want = storage
            .tracks()
            .edition_extras(album_id)
            .await
            .expect("marks after the want");
        let unwanted = collaborators
            .set_track_wanted(artist.id, album_id, track_ids[1], false)
            .await
            .expect("bonus track unwanted");

        assert_eq!(
            (
                [
                    TrackWantOutcome::NotFound,
                    TrackWantOutcome::OnStandardEdition,
                    TrackWantOutcome::Set,
                ],
                std::collections::HashMap::from([(track_ids[1], cider_core::EditionExtra::Wanted)]),
                TrackWantOutcome::Set,
                std::collections::HashMap::from([(
                    track_ids[1],
                    cider_core::EditionExtra::Optional,
                )]),
            ),
            (
                outcomes,
                after_want,
                unwanted,
                storage
                    .tracks()
                    .edition_extras(album_id)
                    .await
                    .expect("marks after the unwant"),
            ),
            "a wrong artist path is not found, a standard-edition track cannot be made \
             optional, the optional bonus is wanted again, and unwanting it makes it optional",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn add_with_unknown_artist_mbid_is_metadata_not_found() {
        // The fake returns NotFound for an unseeded artist; the orchestration
        // classifies it to MetadataNotFound (→ 404 at the API).
        let (storage, root_id, quality_id, _dir) = seeded_storage().await;
        let (bus, _disp) = quiet_bus();
        let collaborators = collaborators_with(
            &storage,
            FakeMusicMetadataProvider::new(),
            bus,
            cider_search::AdapterCache::default(),
        );
        let request = AddArtist {
            mb_id: MbId::try_from(ARTIST_MBID).expect("mbid"),
            root_folder_id: root_id,
            quality_profile_id: quality_id,
            metadata_profile_id: 1,
            monitored: true,
            release_group: None,
        };
        let err = collaborators
            .add(&request, Timestamp::now())
            .await
            .expect_err("unknown artist");
        assert!(matches!(err, ImportError::MetadataNotFound { .. }));
        storage.close().await;
    }

    async fn album_release_groups(storage: &Storage, artist_id: i64) -> BTreeSet<String> {
        storage
            .albums()
            .by_artist(artist_id)
            .await
            .expect("albums")
            .into_iter()
            .filter_map(|album| album.mb_id.map(|mb_id| mb_id.as_str().to_owned()))
            .collect()
    }

    // MusicBrainz lists a release group under every artist it credits. An add
    // whose discography lists one another artist's album already holds adds
    // every other release group and leaves that album with its artist.
    #[tokio::test]
    async fn add_skips_a_release_group_another_artist_already_holds() {
        let (storage, root_id, quality_id, _dir) = seeded_storage().await;
        let profile_id = standard_profile(&storage).await;
        let holder = storage
            .artists()
            .create(&test_util::new_artist(
                "20syl",
                Placement {
                    root_folder_id: root_id,
                    quality_profile_id: quality_id,
                },
                profile_id,
            ))
            .await
            .expect("the artist holding the shared album")
            .id;
        let shared = album_meta("04", "A Comp", ReleaseType::Compilation);
        let held = storage
            .albums()
            .create(&super::new_album(holder, shared.clone(), false))
            .await
            .expect("the shared album");
        let (collaborators, request) = add_request(&storage, root_id, quality_id, profile_id);

        let artist = collaborators
            .add(&request, at(5_000))
            .await
            .expect("an add listing a release group another artist holds succeeds");

        assert_eq!(
            BTreeSet::from([
                "00000000-0000-0000-0000-000000000001".to_owned(),
                "00000000-0000-0000-0000-000000000002".to_owned(),
                "00000000-0000-0000-0000-000000000003".to_owned(),
            ]),
            album_release_groups(&storage, artist.id).await,
            "the add brings every release group but the one another artist holds",
        );
        assert_eq!(
            Some(held),
            storage
                .albums()
                .by_mb_id(&shared.mb_id)
                .await
                .expect("read the shared album"),
            "the shared album stays with the artist that brought it first, unchanged",
        );
        storage.close().await;
    }

    // In browse order.
    const BROWSED_RELEASE_GROUPS: [&str; 3] = [
        "00000000-0000-0000-0000-0000000000b1",
        "00000000-0000-0000-0000-0000000000b2",
        "00000000-0000-0000-0000-0000000000b3",
    ];

    // Each test mounts the release-group browse it needs.
    async fn musicbrainz_artist() -> wiremock::MockServer {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/ws/2/artist/{ARTIST_MBID}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": ARTIST_MBID,
                "name": "Pink Floyd",
                "sort-name": "Pink Floyd"
            })))
            .expect(1)
            .mount(&server)
            .await;
        server
    }

    async fn mount_first_release_group_page(
        server: &wiremock::MockServer,
        response: wiremock::ResponseTemplate,
    ) {
        use wiremock::Mock;
        use wiremock::matchers::{method, path, query_param};
        Mock::given(method("GET"))
            .and(path("/ws/2/release-group"))
            .and(query_param("artist", ARTIST_MBID))
            .and(query_param("release-group-status", "website-default"))
            .respond_with(response)
            .up_to_n_times(1)
            .expect(1)
            .mount(server)
            .await;
    }

    async fn mount_release_group_page_at(
        server: &wiremock::MockServer,
        offset: &str,
        response: wiremock::ResponseTemplate,
    ) {
        use wiremock::Mock;
        use wiremock::matchers::{method, path, query_param};
        Mock::given(method("GET"))
            .and(path("/ws/2/release-group"))
            .and(query_param("artist", ARTIST_MBID))
            .and(query_param("release-group-status", "website-default"))
            .and(query_param("offset", offset))
            .respond_with(response)
            .expect(1)
            .mount(server)
            .await;
    }

    fn release_group_page(count: usize, ids: &[&str]) -> wiremock::ResponseTemplate {
        let groups: Vec<serde_json::Value> = ids
            .iter()
            .map(|id| serde_json::json!({ "id": id, "title": "Animals", "primary-type": "Album" }))
            .collect();
        wiremock::ResponseTemplate::new(200).set_body_json(
            serde_json::json!({ "release-group-count": count, "release-groups": groups }),
        )
    }

    // MusicBrainz is read once per request, never retried.
    fn musicbrainz_add_request(
        storage: &Storage,
        musicbrainz: &wiremock::MockServer,
        root_id: i64,
        quality_id: i64,
        metadata_profile_id: i64,
    ) -> (MusicCollaborators, AddArtist) {
        let base = BaseUrl::parse(&format!("{}/ws/2/", musicbrainz.uri())).expect("base url");
        let config = MusicBrainzConfig::new("cider-test/0.0 ( test@example.com )".to_owned())
            .expect("musicbrainz config")
            .with_base_url(base);
        let no_retry = RetryPolicy {
            max_attempts: 1,
            base_backoff_ms: 1,
            max_backoff_ms: 1,
        };
        let provider =
            MusicBrainzProvider::create_with_retry(config, no_retry).expect("musicbrainz provider");
        let (bus, _disp) = quiet_bus();
        let collaborators = collaborators_with(storage, provider, bus, AdapterCache::default());
        let request = AddArtist {
            mb_id: MbId::try_from(ARTIST_MBID).expect("mbid"),
            root_folder_id: root_id,
            quality_profile_id: quality_id,
            metadata_profile_id,
            monitored: true,
            release_group: None,
        };
        (collaborators, request)
    }

    // A discography longer than one browse page is read page by page, and the
    // add brings the release groups of every page.
    #[tokio::test]
    async fn add_brings_every_release_group_of_a_paged_browse() {
        let musicbrainz = musicbrainz_artist().await;
        mount_first_release_group_page(
            &musicbrainz,
            release_group_page(3, &BROWSED_RELEASE_GROUPS[..2]),
        )
        .await;
        mount_release_group_page_at(
            &musicbrainz,
            "2",
            release_group_page(3, &BROWSED_RELEASE_GROUPS[2..]),
        )
        .await;
        let (storage, root_id, quality_id, _dir) = seeded_storage().await;
        let profile_id = standard_profile(&storage).await;
        let (collaborators, request) =
            musicbrainz_add_request(&storage, &musicbrainz, root_id, quality_id, profile_id);

        let artist = collaborators
            .add(&request, at(5_000))
            .await
            .expect("an artist whose browse spans two pages is added");

        assert_eq!(
            BTreeSet::from(BROWSED_RELEASE_GROUPS.map(str::to_owned)),
            album_release_groups(&storage, artist.id).await,
            "the add brings the release groups of both browse pages",
        );
        storage.close().await;
    }

    // An artist listing more release groups than cider adds is refused whole:
    // the add fails with the listed count and the bound, and leaves no artist
    // (and so no album) behind.
    #[tokio::test]
    async fn add_of_an_artist_listing_more_release_groups_than_cider_adds_is_refused() {
        let musicbrainz = musicbrainz_artist().await;
        mount_first_release_group_page(
            &musicbrainz,
            release_group_page(1_001, &BROWSED_RELEASE_GROUPS),
        )
        .await;
        let (storage, root_id, quality_id, _dir) = seeded_storage().await;
        let profile_id = standard_profile(&storage).await;
        let (collaborators, request) =
            musicbrainz_add_request(&storage, &musicbrainz, root_id, quality_id, profile_id);

        let err = collaborators
            .add(&request, at(5_000))
            .await
            .expect_err("an artist listing more than 1000 release groups is refused");

        assert!(
            matches!(
                err,
                ImportError::TooManyReleaseGroups {
                    listed: 1_001,
                    limit: 1_000
                }
            ),
            "the refusal carries the listed count and the bound, got {err:?}",
        );
        assert!(
            storage.artists().list().await.expect("artists").is_empty(),
            "a refused add leaves no artist behind",
        );
        storage.close().await;
    }

    async fn mount_every_release_group(server: &wiremock::MockServer) {
        use wiremock::Mock;
        use wiremock::matchers::{method, path, query_param_is_missing};
        Mock::given(method("GET"))
            .and(path("/ws/2/release-group"))
            .and(query_param_is_missing("release-group-status"))
            .respond_with(release_group_page(
                2,
                &[BROWSED_RELEASE_GROUPS[0], LEFT_OUT_RELEASE_GROUP],
            ))
            .expect(0)
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn add_on_albums_only_monitors_no_release_group_the_artist_page_leaves_out() {
        let musicbrainz = musicbrainz_artist().await;
        mount_first_release_group_page(
            &musicbrainz,
            release_group_page(1, &BROWSED_RELEASE_GROUPS[..1]),
        )
        .await;
        mount_every_release_group(&musicbrainz).await;
        let (storage, root_id, quality_id, _dir) = seeded_storage().await;
        let profile_id = default_profile(&storage).await;
        let (collaborators, request) =
            musicbrainz_add_request(&storage, &musicbrainz, root_id, quality_id, profile_id);

        let artist = collaborators
            .add(&request, at(5_000))
            .await
            .expect("the artist is added");

        let listed = BTreeSet::from([BROWSED_RELEASE_GROUPS[0].to_owned()]);
        assert_eq!(
            (listed.clone(), listed),
            (
                album_release_groups(&storage, artist.id).await,
                monitored_release_groups(&storage, artist.id).await,
            ),
            "the album the artist page lists is added and monitored; the bootleg-only album \
             it leaves out is not added at all",
        );
        storage.close().await;
    }

    // Shaped as MusicBrainz answers `release-group/<id>?inc=artist-credits+releases`.
    fn credited_lookup_answer(answered: &str, credited_artist: &str) -> wiremock::ResponseTemplate {
        wiremock::ResponseTemplate::new(200).set_body_json(json!({
            "id": answered,
            "title": "Pulse Bootleg",
            "primary-type": "Album",
            "secondary-types": ["Live"],
            "first-release-date": "1995",
            "artist-credit": [{
                "name": "Pink Floyd",
                "joinphrase": "",
                "artist": { "id": credited_artist, "name": "Pink Floyd" }
            }],
            "releases": [{ "title": "Pulse Bootleg", "status": "Bootleg" }]
        }))
    }

    async fn mount_credited_lookup(
        server: &wiremock::MockServer,
        requested: &str,
        response: wiremock::ResponseTemplate,
    ) {
        use wiremock::Mock;
        use wiremock::matchers::{method, path, query_param};
        Mock::given(method("GET"))
            .and(path(format!("/ws/2/release-group/{requested}")))
            .and(query_param("inc", "artist-credits+releases"))
            .respond_with(response)
            .expect(1)
            .mount(server)
            .await;
    }

    async fn monitored_release_groups(storage: &Storage, artist_id: i64) -> BTreeSet<String> {
        storage
            .albums()
            .by_artist(artist_id)
            .await
            .expect("albums")
            .into_iter()
            .filter(|album| album.monitored)
            .filter_map(|album| album.mb_id.map(|mb_id| mb_id.as_str().to_owned()))
            .collect()
    }

    const LEFT_OUT_RELEASE_GROUP: &str = "00000000-0000-0000-0000-0000000000c1";

    #[tokio::test]
    async fn add_picking_a_release_group_the_browse_leaves_out_adds_it_monitored() {
        let musicbrainz = musicbrainz_artist().await;
        mount_first_release_group_page(
            &musicbrainz,
            release_group_page(1, &BROWSED_RELEASE_GROUPS[..1]),
        )
        .await;
        mount_credited_lookup(
            &musicbrainz,
            LEFT_OUT_RELEASE_GROUP,
            credited_lookup_answer(LEFT_OUT_RELEASE_GROUP, ARTIST_MBID),
        )
        .await;
        let (storage, root_id, quality_id, _dir) = seeded_storage().await;
        let profile_id = default_profile(&storage).await;
        let (collaborators, mut request) =
            musicbrainz_add_request(&storage, &musicbrainz, root_id, quality_id, profile_id);
        request.release_group = Some(MbId::try_from(LEFT_OUT_RELEASE_GROUP).expect("mbid"));

        let artist = collaborators
            .add(&request, at(5_000))
            .await
            .expect("a pick MusicBrainz credits the artist with is added");

        assert_eq!(
            BTreeMap::from([
                (BROWSED_RELEASE_GROUPS[0].to_owned(), false),
                (LEFT_OUT_RELEASE_GROUP.to_owned(), true),
            ]),
            monitoring_by_release_group(&storage, artist.id).await,
            "the live pick the browse leaves out joins the listed album and alone is monitored",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn add_picking_a_merged_release_group_another_artist_holds_adds_nothing() {
        let musicbrainz = musicbrainz_artist().await;
        mount_first_release_group_page(
            &musicbrainz,
            release_group_page(1, &BROWSED_RELEASE_GROUPS[..1]),
        )
        .await;
        mount_credited_lookup(
            &musicbrainz,
            LEFT_OUT_RELEASE_GROUP,
            credited_lookup_answer(BROWSED_RELEASE_GROUPS[0], ARTIST_MBID),
        )
        .await;
        let (storage, root_id, quality_id, _dir) = seeded_storage().await;
        let profile_id = default_profile(&storage).await;
        let holder = storage
            .artists()
            .create(&test_util::new_artist(
                "20syl",
                Placement {
                    root_folder_id: root_id,
                    quality_profile_id: quality_id,
                },
                profile_id,
            ))
            .await
            .expect("the artist holding the survivor")
            .id;
        let survivor = AlbumMetadata {
            mb_id: MbId::try_from(BROWSED_RELEASE_GROUPS[0]).expect("mbid"),
            ..album_meta("01", "Animals", ReleaseType::Album)
        };
        held_album(&storage, holder, survivor).await;
        let (collaborators, mut request) =
            musicbrainz_add_request(&storage, &musicbrainz, root_id, quality_id, profile_id);
        request.release_group = Some(MbId::try_from(LEFT_OUT_RELEASE_GROUP).expect("mbid"));

        let refusal = collaborators.add(&request, at(5_000)).await;

        assert_eq!(
            (true, 1),
            (
                matches!(
                    refusal,
                    Err(ImportError::ReleaseGroupHeldByAnotherArtist { ref release_group })
                        if release_group == LEFT_OUT_RELEASE_GROUP
                ),
                storage.artists().list().await.expect("artists").len(),
            ),
            "the group the pick survives as is another artist's album, so nothing is added, \
             got {refusal:?}",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn add_picking_a_merged_release_group_takes_the_group_it_survives_as() {
        let musicbrainz = musicbrainz_artist().await;
        mount_first_release_group_page(
            &musicbrainz,
            release_group_page(1, &BROWSED_RELEASE_GROUPS[..1]),
        )
        .await;
        mount_credited_lookup(
            &musicbrainz,
            LEFT_OUT_RELEASE_GROUP,
            credited_lookup_answer(BROWSED_RELEASE_GROUPS[0], ARTIST_MBID),
        )
        .await;
        let (storage, root_id, quality_id, _dir) = seeded_storage().await;
        let profile_id = custom_profile(&storage, MetadataProfileKind::None, Vec::new()).await;
        let (collaborators, mut request) =
            musicbrainz_add_request(&storage, &musicbrainz, root_id, quality_id, profile_id);
        request.release_group = Some(MbId::try_from(LEFT_OUT_RELEASE_GROUP).expect("mbid"));

        let artist = collaborators
            .add(&request, at(5_000))
            .await
            .expect("a merged pick is added as the group it survives as");

        let survivor = BTreeSet::from([BROWSED_RELEASE_GROUPS[0].to_owned()]);
        assert_eq!(
            (survivor.clone(), survivor),
            (
                album_release_groups(&storage, artist.id).await,
                monitored_release_groups(&storage, artist.id).await,
            ),
            "the pick is the listed group MusicBrainz answered with, stored once and \
             monitored as the pick on a profile that allows nothing",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn adding_a_tracked_artist_again_with_an_album_it_holds_says_the_artist_is_tracked() {
        let (storage, root_id, quality_id, _dir) = seeded_storage().await;
        let artist_id = the_providers_artist(&storage, root_id, quality_id).await;
        let animals = album_meta("01", "Animals", ReleaseType::Album);
        let held = held_album(&storage, artist_id, animals.clone()).await;
        let default = default_profile(&storage).await;
        let (collaborators, mut request) = add_request(&storage, root_id, quality_id, default);
        request.release_group = Some(animals.mb_id);

        let refusal = collaborators.add(&request, at(5_000)).await;

        assert_eq!(
            (true, vec![held]),
            (
                matches!(
                    refusal,
                    Err(ImportError::Storage(StorageError::AlreadyExists(_)))
                ),
                albums_of(&storage, artist_id).await,
            ),
            "the refusal names the artist, not another artist's album, got {refusal:?}",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn add_picking_a_release_group_crediting_another_artist_adds_nothing() {
        let musicbrainz = musicbrainz_artist().await;
        mount_first_release_group_page(
            &musicbrainz,
            release_group_page(1, &BROWSED_RELEASE_GROUPS[..1]),
        )
        .await;
        mount_credited_lookup(
            &musicbrainz,
            LEFT_OUT_RELEASE_GROUP,
            credited_lookup_answer(
                LEFT_OUT_RELEASE_GROUP,
                "00000000-0000-4000-8000-0000000000ff",
            ),
        )
        .await;
        let (storage, root_id, quality_id, _dir) = seeded_storage().await;
        let profile_id = default_profile(&storage).await;
        let (collaborators, mut request) =
            musicbrainz_add_request(&storage, &musicbrainz, root_id, quality_id, profile_id);
        request.release_group = Some(MbId::try_from(LEFT_OUT_RELEASE_GROUP).expect("mbid"));

        let err = collaborators
            .add(&request, at(5_000))
            .await
            .expect_err("a pick crediting only another artist is refused");

        assert!(
            matches!(err, ImportError::ReleaseGroupNotListed { .. }),
            "the add answers the release group is not the artist's, got {err:?}",
        );
        assert!(
            storage.artists().list().await.expect("artists").is_empty(),
            "nothing is added",
        );
        storage.close().await;
    }

    const MERGED_AWAY: &str = "00000000-0000-0000-0000-0000000000f1";

    async fn the_providers_artist(storage: &Storage, root_id: i64, quality_id: i64) -> i64 {
        let profile = default_profile(storage).await;
        storage
            .artists()
            .create(&NewArtist {
                mb_id: Some(MbId::try_from(ARTIST_MBID).expect("mbid")),
                ..test_util::new_artist(
                    "Pink Floyd",
                    Placement {
                        root_folder_id: root_id,
                        quality_profile_id: quality_id,
                    },
                    profile,
                )
            })
            .await
            .expect("the artist the library holds")
            .id
    }

    async fn held_album(storage: &Storage, artist_id: i64, album: AlbumMetadata) -> Album {
        storage
            .albums()
            .create(&super::new_album(artist_id, album, false))
            .await
            .expect("the artist's unmonitored album")
    }

    async fn albums_of(storage: &Storage, artist_id: i64) -> Vec<Album> {
        storage
            .albums()
            .by_artist(artist_id)
            .await
            .expect("the artist's albums")
    }

    fn adding(storage: &Storage, provider: FakeMusicMetadataProvider) -> MusicCollaborators {
        let (bus, _disp) = quiet_bus();
        collaborators_with(storage, provider, bus, AdapterCache::default())
    }

    #[tokio::test]
    async fn an_album_added_to_a_held_artist_is_stored_monitored() {
        let (storage, root_id, quality_id, _dir) = seeded_storage().await;
        let artist_id = the_providers_artist(&storage, root_id, quality_id).await;
        let animals = album_meta("01", "Animals", ReleaseType::Album);
        let collaborators = adding(
            &storage,
            fake_provider().with_release_group(&animals.mb_id, animals.clone()),
        );

        let added = collaborators
            .add_to_artist(artist_id, &animals.mb_id)
            .await
            .expect("an album MusicBrainz credits the artist with is added");

        let stored = storage.albums().by_artist(artist_id).await.expect("albums");
        assert_eq!(
            (
                stored.first().cloned().map(AlbumAddition::Added),
                vec![(Some(animals.mb_id), true)],
            ),
            (
                added,
                stored
                    .into_iter()
                    .map(|album| (album.mb_id, album.monitored))
                    .collect::<Vec<_>>(),
            ),
            "the album is stored once under the artist, monitored, and answered as added",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn adding_an_album_the_artist_holds_monitors_that_one_row_and_asks_musicbrainz_nothing() {
        let (storage, root_id, quality_id, _dir) = seeded_storage().await;
        let artist_id = the_providers_artist(&storage, root_id, quality_id).await;
        let animals = album_meta("01", "Animals", ReleaseType::Album);
        let held = held_album(&storage, artist_id, animals.clone()).await;
        let provider = fake_provider();
        let asked = provider.clone();
        let collaborators = adding(&storage, provider);

        let added = collaborators
            .add_to_artist(artist_id, &animals.mb_id)
            .await
            .expect("the held album is monitored");

        let monitored = Album {
            monitored: true,
            ..held
        };
        assert_eq!(
            (
                Some(AlbumAddition::Monitored(monitored.clone())),
                vec![monitored],
                0,
            ),
            (
                added,
                storage.albums().by_artist(artist_id).await.expect("albums"),
                asked.calls(MusicCall::CreditedReleaseGroup),
            ),
            "the artist's album is monitored in place, with no MusicBrainz request",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_album_the_operator_deleted_can_be_added_back() {
        let (storage, root_id, quality_id, _dir) = seeded_storage().await;
        let artist_id = the_providers_artist(&storage, root_id, quality_id).await;
        let animals = album_meta("01", "Animals", ReleaseType::Album);
        let held = held_album(&storage, artist_id, animals.clone()).await;
        storage
            .albums()
            .delete_by_operator(held.id)
            .await
            .expect("the operator's delete");
        let collaborators = adding(
            &storage,
            fake_provider().with_release_group(&animals.mb_id, animals.clone()),
        );

        let added = collaborators
            .add_to_artist(artist_id, &animals.mb_id)
            .await
            .expect("the deleted album is added back");

        assert_eq!(
            (true, false),
            (
                matches!(added, Some(AlbumAddition::Added(_))),
                storage
                    .albums()
                    .is_removed(&MbId::try_from(ARTIST_MBID).expect("mbid"), &animals.mb_id)
                    .await
                    .expect("is removed"),
            ),
            "the album is created again and no longer reads as removed",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_merged_release_group_lands_on_the_album_it_survives_as() {
        let (storage, root_id, quality_id, _dir) = seeded_storage().await;
        let artist_id = the_providers_artist(&storage, root_id, quality_id).await;
        let animals = album_meta("01", "Animals", ReleaseType::Album);
        let held = held_album(&storage, artist_id, animals.clone()).await;
        let merged_away = MbId::try_from(MERGED_AWAY).expect("mbid");
        let collaborators = adding(
            &storage,
            fake_provider().with_release_group(&merged_away, animals),
        );

        let added = collaborators
            .add_to_artist(artist_id, &merged_away)
            .await
            .expect("a merged id lands on its survivor");

        let monitored = Album {
            monitored: true,
            ..held
        };
        assert_eq!(
            (
                Some(AlbumAddition::Monitored(monitored.clone())),
                vec![monitored],
            ),
            (
                added,
                storage.albums().by_artist(artist_id).await.expect("albums"),
            ),
            "the survivor the artist holds is monitored, with no second row",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_album_another_artist_holds_or_musicbrainz_does_not_credit_adds_nothing() {
        let (storage, root_id, quality_id, _dir) = seeded_storage().await;
        let artist_id = the_providers_artist(&storage, root_id, quality_id).await;
        let placement = Placement {
            root_folder_id: root_id,
            quality_profile_id: quality_id,
        };
        let profile = default_profile(&storage).await;
        let other = storage
            .artists()
            .create(&NewArtist {
                mb_id: Some(MbId::try_from("a0000000-0000-4000-8000-0000000000ff").expect("mbid")),
                ..test_util::new_artist("Another Artist", placement, profile)
            })
            .await
            .expect("the other artist")
            .id;
        let without_id = storage
            .artists()
            .create(&test_util::new_artist(
                "No MusicBrainz id",
                placement,
                profile,
            ))
            .await
            .expect("an artist with no MusicBrainz id")
            .id;
        let ep = album_meta("02", "An EP", ReleaseType::Ep);
        held_album(&storage, other, ep.clone()).await;
        let uncredited = album_meta("98", "Not theirs", ReleaseType::Album);
        let survives_as_the_ep = MbId::try_from(MERGED_AWAY).expect("mbid");
        let unknown = album_meta("97", "Unknown", ReleaseType::Album).mb_id;
        let animals = album_meta("01", "Animals", ReleaseType::Album);
        let collaborators = adding(
            &storage,
            fake_provider()
                .with_release_group(&uncredited.mb_id, uncredited.clone())
                .with_release_group(&survives_as_the_ep, ep.clone())
                .with_release_group(&animals.mb_id, animals.clone()),
        );
        let before = (
            albums_of(&storage, artist_id).await,
            albums_of(&storage, other).await,
        );

        let mut outcomes = Vec::new();
        for (artist, group) in [
            (artist_id, &ep.mb_id),
            (artist_id, &survives_as_the_ep),
            (artist_id, &uncredited.mb_id),
            (artist_id, &unknown),
            (without_id, &animals.mb_id),
        ] {
            outcomes.push(match collaborators.add_to_artist(artist, group).await {
                Err(ImportError::ReleaseGroupHeldByAnotherArtist { .. }) => "another artist's",
                Err(ImportError::ReleaseGroupNotListed { .. }) => "not credited",
                other => panic!("an add that must add nothing answered {other:?}"),
            });
        }

        assert_eq!(
            (
                vec![
                    "another artist's",
                    "another artist's",
                    "not credited",
                    "not credited",
                    "not credited",
                ],
                before,
            ),
            (
                outcomes,
                (
                    albums_of(&storage, artist_id).await,
                    albums_of(&storage, other).await,
                ),
            ),
            "a group another artist's album holds, by id or as the group it survives as, is \
             refused; an uncredited or unknown group, or an artist with no id, is not listed; \
             no album changes",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn getting_the_studio_albums_monitors_as_many_as_the_artists_detail_counted() {
        let (storage, root_id, quality_id, _dir) = seeded_storage().await;
        let artist_id = the_providers_artist(&storage, root_id, quality_id).await;
        for (suffix, title, release_type) in [
            ("01", "Animals", ReleaseType::Album),
            ("02", "An EP", ReleaseType::Ep),
            ("03", "Meddle", ReleaseType::Album),
        ] {
            held_album(&storage, artist_id, album_meta(suffix, title, release_type)).await;
        }
        let collaborators = adding(&storage, fake_provider());
        let lacking = async || {
            collaborators
                .detail(artist_id)
                .await
                .expect("the detail reads")
                .expect("the artist is stored")
                .studio_albums_lacking
        };

        let before = lacking().await;
        let got = collaborators.monitor_studio_albums(artist_id, before).await;
        let after = lacking().await;
        let unknown = collaborators.monitor_studio_albums(404, 2).await;

        assert_eq!(
            (2, Some(2), 0, None, BTreeSet::from([ReleaseType::Album])),
            (
                before,
                got.expect("the albums are monitored"),
                after,
                unknown.expect("no artist is no error"),
                monitored_release_types(&storage, artist_id).await,
            ),
            "the count served is the count monitored, the EP left alone, and no artist answers none",
        );
        storage.close().await;
    }

    async fn stopped_then_lacking(collaborators: &MusicCollaborators, artist_id: i64) -> u64 {
        collaborators
            .update(
                artist_id,
                &ArtistPatch {
                    monitored: Some(false),
                    ..ArtistPatch::default()
                },
            )
            .await
            .expect("every album is unmonitored");
        collaborators
            .detail(artist_id)
            .await
            .expect("the detail reads")
            .expect("the artist is stored")
            .studio_albums_lacking
    }

    #[tokio::test]
    async fn a_new_artists_pick_its_page_leaves_out_is_never_a_studio_album_to_get() {
        let (storage, root_id, quality_id, _dir) = seeded_storage().await;
        let default = default_profile(&storage).await;
        let (_, mut request) = add_request(&storage, root_id, quality_id, default);
        let bootleg = album_meta("c1", "Live in Praha", ReleaseType::Album);
        request.release_group = Some(bootleg.mb_id.clone());
        let collaborators = adding(
            &storage,
            fake_provider().with_left_out_release_group(&request.mb_id, bootleg),
        );

        let artist = collaborators
            .add(&request, at(5_000))
            .await
            .expect("the pick is credited to the artist");

        assert_eq!(
            1,
            stopped_then_lacking(&collaborators, artist.id).await,
            "Animals, which the artist page lists, and not the bootleg it leaves out",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_album_added_by_its_id_is_a_studio_album_to_get_only_when_the_artist_page_lists_it()
    {
        let animals = album_meta("01", "Animals", ReleaseType::Album);
        let bootleg = album_meta("c1", "Live in Praha", ReleaseType::Album);
        for (album, by_the_scan, lacking) in [
            (&animals, false, 1),
            (&bootleg, false, 0),
            (&animals, true, 1),
            (&bootleg, true, 0),
        ] {
            let (storage, root_id, quality_id, _dir) = seeded_storage().await;
            let artist_id = the_providers_artist(&storage, root_id, quality_id).await;
            let artist_mb_id = MbId::try_from(ARTIST_MBID).expect("mbid");
            let collaborators = adding(
                &storage,
                fake_provider().with_left_out_release_group(&artist_mb_id, bootleg.clone()),
            );
            let artist = storage
                .artists()
                .by_id(artist_id)
                .await
                .expect("the artist reads")
                .expect("the artist is stored");

            let stored = if by_the_scan {
                let added = collaborators.add_album(&artist, &album.mb_id).await;
                matches!(added, Ok(Ok(AlbumAdd::Created(_))))
            } else {
                let added = collaborators.add_to_artist(artist_id, &album.mb_id).await;
                matches!(added, Ok(Some(AlbumAddition::Added(_))))
            };

            assert_eq!(
                (true, lacking),
                (
                    stored,
                    stopped_then_lacking(&collaborators, artist_id).await
                ),
                "{} added by its id, by the scan: {by_the_scan}",
                album.title,
            );
            storage.close().await;
        }
    }

    #[tokio::test]
    async fn a_stale_number_of_studio_albums_monitors_nothing_and_names_todays() {
        let (storage, root_id, quality_id, _dir) = seeded_storage().await;
        let artist_id = the_providers_artist(&storage, root_id, quality_id).await;
        for (suffix, title) in [("01", "Animals"), ("02", "Meddle")] {
            let album = album_meta(suffix, title, ReleaseType::Album);
            held_album(&storage, artist_id, album).await;
        }

        let refused = adding(&storage, fake_provider())
            .monitor_studio_albums(artist_id, 1)
            .await;

        assert!(
            matches!(
                refused,
                Err(ImportError::StudioAlbumsChanged {
                    named: 1,
                    lacking: 2
                })
            ),
            "one album was named and two lack: {refused:?}",
        );
        assert_eq!(
            BTreeSet::new(),
            monitored_release_types(&storage, artist_id).await,
            "nothing is monitored",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn adding_an_album_to_no_artist_answers_none() {
        let (storage, _root_id, _quality_id, _dir) = seeded_storage().await;
        let collaborators = adding(&storage, fake_provider());

        let added = collaborators
            .add_to_artist(404, &album_meta("01", "Animals", ReleaseType::Album).mb_id)
            .await
            .expect("no artist is no error");

        assert_eq!(None, added, "an artist id the library lacks answers none");
        storage.close().await;
    }

    #[test]
    fn map_metadata_error_classifies_every_variant() {
        use cider_metadata::MetadataError as E;
        assert!(matches!(
            map_metadata_error(E::RateLimited),
            ImportError::ProviderRateLimited
        ));
        assert!(matches!(
            map_metadata_error(E::NotFound),
            ImportError::MetadataNotFound { .. }
        ));
        assert!(matches!(
            map_metadata_error(E::AuthFailed {
                reason: "x".to_owned()
            }),
            ImportError::Metadata(_)
        ));
        assert!(matches!(
            map_metadata_error(E::Malformed {
                detail: "x".to_owned()
            }),
            ImportError::Metadata(_)
        ));
        assert!(matches!(
            map_metadata_error(E::TooManyReleaseGroups {
                listed: 1_500,
                limit: 1_000
            }),
            ImportError::TooManyReleaseGroups {
                listed: 1_500,
                limit: 1_000
            }
        ));
    }

    pub(in crate::music) const ALBUM_RG: &str = "f22942a1-6f70-4f48-866e-238cb2308fbd";

    pub(in crate::music) fn track_meta(
        disc: u16,
        number: u16,
        title: &str,
    ) -> cider_core::TrackMetadata {
        cider_core::TrackMetadata {
            mb_id: None,
            disc_number: disc,
            track_number: number,
            title: title.to_owned(),
            artist_credit: "Pink Floyd".to_owned(),
            duration_ms: Some(200_000),
        }
    }

    // The track list is the source the track refresh reads.
    pub(in crate::music) fn provider_with_tracks(
        tracks: Vec<cider_core::TrackMetadata>,
    ) -> FakeMusicMetadataProvider {
        let artist_mb = MbId::try_from(ARTIST_MBID).expect("artist mbid");
        let rg = MbId::try_from(ALBUM_RG).expect("rg mbid");
        FakeMusicMetadataProvider::new()
            .with_artist(ArtistMetadata {
                mb_id: artist_mb.clone(),
                name: "Pink Floyd".to_owned(),
                sort_name: Some("Pink Floyd".to_owned()),
                disambiguation: None,
                country: Some("GB".to_owned()),
                genres: Vec::new(),
                wikidata_qid: None,
            })
            .with_release_groups(
                &artist_mb,
                vec![AlbumMetadata {
                    mb_id: rg.clone(),
                    title: "Animals".to_owned(),
                    release_type: ReleaseType::Album,
                    year: Some(1977),
                }],
            )
            .with_tracks(&rg, tracks)
    }

    #[tokio::test]
    async fn getting_an_album_dated_ahead_searches_nothing_before_its_day() {
        const ITS_DAY: i64 = 20_000;
        let (storage, root_id, quality_id, _dir) = seeded_storage().await;
        let artist_id = the_providers_artist(&storage, root_id, quality_id).await;
        let album = storage
            .albums()
            .create(&NewAlbum {
                artist_id,
                mb_id: Some(MbId::try_from(ALBUM_RG).expect("rg mbid")),
                title: "Animals".to_owned(),
                release_type: ReleaseType::Album,
                released_at: Some(at(ITS_DAY)),
                monitored: false,
            })
            .await
            .expect("the album dated ahead");
        qbit_row(&storage, "qbit", "http://127.0.0.1:8080", true).await;
        let indexer =
            cider_test_support::mocks::tv_newznab_mock("Another Release", "magnet:?xt=x").await;
        storage
            .indexers()
            .create(&test_util::new_indexer(
                "primary",
                TrackerKind::Torznab,
                &format!("{}/api", indexer.uri()),
                &[3040],
            ))
            .await
            .expect("indexer");
        let collaborators = loopback_collaborators(
            &storage,
            provider_with_tracks(vec![track_meta(1, 1, "Dogs")]),
        );

        let got = collaborators
            .add_to_artist(artist_id, &MbId::try_from(ALBUM_RG).expect("rg mbid"))
            .await
            .expect("the held album is monitored");
        collaborators
            .fill_tracklists(artist_id, at(10_000))
            .await
            .expect("the tracklist is filled");
        let mut searches = Vec::new();
        for day in [10_000, ITS_DAY] {
            searches.push(
                collaborators
                    .search_album_missing(album.id, at(day))
                    .await
                    .expect("the album search runs")
                    .expect("the album is stored")
                    .considered,
            );
        }

        assert_eq!(
            (
                Some(AlbumAddition::Monitored(Album {
                    monitored: true,
                    ..album
                })),
                vec![0, 1],
            ),
            (got, searches),
            "the album is monitored at once, and searched only from its day on",
        );
        storage.close().await;
    }

    // A manual album grab no enabled download client can take answers the one
    // 400 every grab route gives, never a 502 download failure.
    #[tokio::test]
    async fn an_album_grab_no_enabled_client_accepts_is_no_capable_client() {
        const MAGNET: &str = "magnet:?xt=urn:btih:animalsdeadbeef";
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_id = seed_artist_and_album(&storage, "/music").await;
        let artist_id = storage
            .albums()
            .by_id(album_id)
            .await
            .expect("album")
            .expect("the seeded album")
            .artist_id;
        seed_client(&storage, DownloadClientKind::Soulseek, SOULSEEK_URL).await;
        let (bus, _disp) = quiet_bus();
        let collaborators = collaborators_with(
            &storage,
            FakeMusicMetadataProvider::new(),
            bus,
            AdapterCache::with_policy(EgressPolicy::new(true)),
        );
        let release = GrabRelease {
            release_id: "rid".to_owned(),
            title: "Pink Floyd - Animals (1977) [FLAC]".to_owned(),
            download_url: MAGNET.to_owned(),
            indexer: None,
        };

        let err = collaborators
            .grab_album(
                artist_id,
                album_id,
                &release,
                ReleaseOrigin::AlbumSearch,
                at(10_000),
            )
            .await
            .expect_err("no enabled client accepts a magnet");

        let expected = cider_search::unserviceable_release_message(
            &cider_search::parse_release_url(MAGNET).expect("a magnet"),
        );
        assert!(
            matches!(&err, ImportError::NoCapableClient { detail } if *detail == expected),
            "the album grab names the client a magnet needs, got {err:?}",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn one_copy_grabs_for_two_albums_but_not_twice_for_one() {
        const RELEASE_TITLE: &str = "Pink Floyd - Animals (1977) [FLAC]";
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_id = seed_artist_and_album(&storage, "/music").await;
        let artist_id = storage
            .albums()
            .by_id(album_id)
            .await
            .expect("album")
            .expect("the seeded album")
            .artist_id;
        let other_album_id = storage
            .albums()
            .create(&NewAlbum {
                artist_id,
                mb_id: Some(
                    MbId::try_from("b84ee12a-09ef-421b-82de-0441a926375b").expect("rg mbid"),
                ),
                title: "Wish You Were Here".to_owned(),
                release_type: ReleaseType::Album,
                released_at: Some(at(year_secs(1975))),
                monitored: true,
            })
            .await
            .expect("album")
            .id;
        let qbit = cider_test_support::mocks::qbittorrent_mock("cider", RELEASE_TITLE, "/dl").await;
        seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
        let (bus, _disp) = quiet_bus();
        let collaborators = collaborators_with(
            &storage,
            FakeMusicMetadataProvider::new(),
            bus,
            AdapterCache::with_policy(EgressPolicy::new(true)),
        );
        let release = GrabRelease {
            release_id: "rid".to_owned(),
            title: RELEASE_TITLE.to_owned(),
            download_url: "magnet:?xt=urn:btih:animalsdeadbeef".to_owned(),
            indexer: None,
        };
        let grab = |album| {
            collaborators.grab_album(
                artist_id,
                album,
                &release,
                ReleaseOrigin::AlbumSearch,
                at(10_000),
            )
        };

        let first = grab(album_id).await;
        let other = grab(other_album_id).await;
        let again = grab(album_id).await;

        assert_eq!(
            (true, true, true),
            (
                first.is_ok(),
                other.is_ok(),
                matches!(again, Err(ImportError::AlreadyDownloading)),
            ),
            "one copy grabs for each of two albums and is refused a second time for one, got \
             {first:?}, {other:?}, {again:?}",
        );
        assert_eq!(
            2,
            storage.grab_history().list().await.expect("grabs").len(),
            "one grab row per album",
        );
        storage.close().await;
    }

    // With no client to grab through, a verb that got past the album's guard would fail; it answers not found instead.
    #[tokio::test]
    async fn album_verbs_answer_not_found_for_another_artist_s_album_or_a_missing_one() {
        use cider_api::ArtistLibrary as _;

        let TestStorage { storage, dir: _dir } = storage().await;
        let album_id = seed_artist_and_album(&storage, "/music").await;
        let artist_id = storage
            .albums()
            .by_id(album_id)
            .await
            .expect("album")
            .expect("the seeded album")
            .artist_id;
        let (bus, _disp) = quiet_bus();
        let collaborators = collaborators_with(
            &storage,
            FakeMusicMetadataProvider::new(),
            bus,
            AdapterCache::with_policy(EgressPolicy::new(true)),
        );
        let release = GrabRelease {
            release_id: "rid".to_owned(),
            title: "Pink Floyd - Animals (1977) [FLAC]".to_owned(),
            download_url: "magnet:?xt=urn:btih:animalsdeadbeef".to_owned(),
            indexer: None,
        };

        for (artist, album) in [(artist_id + 999, album_id), (artist_id, album_id + 999)] {
            let grabbed = collaborators
                .grab_album(
                    artist,
                    album,
                    &release,
                    ReleaseOrigin::AlbumSearch,
                    at(10_000),
                )
                .await
                .expect("an album the artist does not hold is no grab failure");
            let toggled = collaborators
                .set_album_monitored(artist, album, false)
                .await
                .expect("an album the artist does not hold is no toggle failure");
            let searched = collaborators.search_album(artist, album).await;
            assert_eq!(
                (None, None, true),
                (
                    grabbed,
                    toggled.map(|toggled| toggled.id),
                    matches!(searched, Err(ImportError::AlbumNotFound { id }) if id == album),
                ),
                "artist {artist}, album {album}: nothing is grabbed, toggled or searched",
            );
        }
        assert!(
            storage
                .albums()
                .by_id(album_id)
                .await
                .expect("album")
                .expect("the seeded album")
                .monitored,
            "the album stays monitored",
        );
        storage.close().await;
    }

    // The client took the operator's release and its grab row gates the album,
    // so a per-track record that cannot be written does not fail the grab.
    #[tokio::test]
    async fn a_manual_album_grab_whose_track_records_fail_still_answers_its_handle() {
        const RELEASE_TITLE: &str = "Pink Floyd - Animals (1977) [FLAC]";
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_id = seed_artist_and_album(&storage, "/music").await;
        let artist_id = storage
            .albums()
            .by_id(album_id)
            .await
            .expect("album")
            .expect("the seeded album")
            .artist_id;
        storage
            .tracks()
            .create(&NewTrack {
                album_id,
                mb_id: None,
                disc_number: 1,
                track_number: 1,
                title: "Pigs on the Wing".to_owned(),
                duration_ms: Some(85_000),
            })
            .await
            .expect("track");
        let qbit = cider_test_support::mocks::qbittorrent_mock("cider", RELEASE_TITLE, "/dl").await;
        seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
        let (bus, _disp) = quiet_bus();
        let collaborators = collaborators_with(
            &storage,
            FakeMusicMetadataProvider::new(),
            bus,
            AdapterCache::with_policy(EgressPolicy::new(true)),
        );
        let release = GrabRelease {
            release_id: "rid".to_owned(),
            title: RELEASE_TITLE.to_owned(),
            download_url: "magnet:?xt=urn:btih:animalsdeadbeef".to_owned(),
            indexer: None,
        };
        cider_test_support::fault::fail_inserts(&storage, "track_history").await;

        let handle = collaborators
            .grab_album(
                artist_id,
                album_id,
                &release,
                ReleaseOrigin::AlbumSearch,
                at(10_000),
            )
            .await
            .expect("the grab the client took succeeds");

        assert_eq!(
            Some(cider_test_support::mocks::QBIT_INFO_HASH.to_owned()),
            handle,
            "the grab answers the handle qBittorrent reported",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_manual_album_grab_announces_the_album_to_webhook_subscribers() {
        const RELEASE_TITLE: &str = "Pink Floyd - Animals (1977) [FLAC]";
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_id = seed_artist_and_album(&storage, "/music").await;
        let artist_id = storage
            .albums()
            .by_id(album_id)
            .await
            .expect("album")
            .expect("the seeded album")
            .artist_id;
        let qbit = cider_test_support::mocks::qbittorrent_mock("cider", RELEASE_TITLE, "/dl").await;
        seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
        let (server, bus, _disp) = event_capture().await;
        let collaborators = collaborators_with(
            &storage,
            FakeMusicMetadataProvider::new(),
            bus,
            AdapterCache::with_policy(EgressPolicy::new(true)),
        );
        let release = GrabRelease {
            release_id: "rid".to_owned(),
            title: RELEASE_TITLE.to_owned(),
            download_url: "magnet:?xt=urn:btih:animalsdeadbeef".to_owned(),
            indexer: None,
        };

        collaborators
            .grab_album(
                artist_id,
                album_id,
                &release,
                ReleaseOrigin::AlbumSearch,
                at(10_000),
            )
            .await
            .expect("the client takes the release");

        let grabbed: Vec<(Value, Value)> = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let grabbed: Vec<_> = server
                    .received_requests()
                    .await
                    .expect("received requests recorded")
                    .iter()
                    .filter_map(|req| serde_json::from_slice::<Value>(&req.body).ok())
                    .filter(|event| event["type"] == "cider.media.grabbed.v1")
                    .map(|event| (event["subject"].clone(), event["data"].clone()))
                    .collect();
                if !grabbed.is_empty() {
                    return grabbed;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap_or_default();
        assert_eq!(
            vec![(
                json!(format!("mb_id:{ALBUM_RG}")),
                json!({
                    "album_id": album_id,
                    "album": "Animals",
                    "artist_id": artist_id,
                    "artist": "Pink Floyd",
                    "release_group_mbid": ALBUM_RG,
                    "release_name": RELEASE_TITLE,
                    "quality": "Flac",
                }),
            )],
            grabbed,
            "the subscriber hears of the album grab once",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_album_grab_of_a_release_naming_no_tier_announces_quality_null() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_id = seed_artist_and_album(&storage, "/music").await;
        let album = storage
            .albums()
            .by_id(album_id)
            .await
            .expect("album")
            .expect("the seeded album");
        let (server, bus, disp) = event_capture().await;

        super::record_and_announce_album_grab(
            &storage,
            &bus,
            &album,
            "Pink Floyd - Animals",
            at(10_000),
        )
        .await;
        drop(bus);
        disp.await.expect("the dispatcher drains its deliveries");

        let qualities: Vec<Value> = server
            .received_requests()
            .await
            .expect("received requests recorded")
            .iter()
            .filter_map(|req| serde_json::from_slice::<Value>(&req.body).ok())
            .filter(|event| event["type"] == "cider.media.grabbed.v1")
            .map(|event| event["data"]["quality"].clone())
            .collect();
        assert_eq!(
            vec![Value::Null],
            qualities,
            "the grab event of a release naming no tier carries quality: null",
        );
    }

    // The album has no tracks.
    pub(in crate::music) async fn seed_artist_and_album(storage: &Storage, root_path: &str) -> i64 {
        let placement = Placement::seed(storage, root_path, music_quality_profile()).await;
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
                mb_id: Some(MbId::try_from(ARTIST_MBID).expect("artist mbid")),
                country: Some("GB".to_owned()),
                added_at: at(2),
                ..test_util::new_artist("Pink Floyd", placement, metadata)
            })
            .await
            .expect("artist");
        let album = storage
            .albums()
            .create(&NewAlbum {
                artist_id: artist.id,
                mb_id: Some(MbId::try_from(ALBUM_RG).expect("rg mbid")),
                title: "Animals".to_owned(),
                release_type: ReleaseType::Album,
                released_at: Some(at(year_secs(1977))),
                monitored: true,
            })
            .await
            .expect("album");
        album.id
    }

    fn year_secs(year: i32) -> i64 {
        civil::date(i16::try_from(year).expect("a civil year"), 1, 1)
            .to_zoned(TimeZone::UTC)
            .expect("valid year")
            .timestamp()
            .as_second()
    }

    // The release-group tag is what the import matches an album by.
    pub(in crate::music) fn write_flac(
        path: &std::path::Path,
        track: u32,
        title: &str,
        release_group: &str,
    ) {
        write_flac_stream(path, &media_files::bare_flac(), track, title, release_group);
    }

    fn write_flac_stream(
        path: &std::path::Path,
        stream: &[u8],
        track: u32,
        title: &str,
        release_group: &str,
    ) {
        use lofty::config::WriteOptions;
        use lofty::prelude::{Accessor as _, ItemKey, TagExt as _};
        use lofty::tag::{Tag, TagType};
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("mkdir fixture parent");
        }
        std::fs::write(path, stream).expect("write the flac stream");
        let mut tag = Tag::new(TagType::VorbisComments);
        tag.set_track(track);
        tag.set_title(title.to_owned());
        tag.insert_text(ItemKey::MusicBrainzReleaseGroupId, release_group.to_owned());
        tag.save_to_path(path, WriteOptions::default())
            .expect("save flac tags");
    }

    pub(in crate::music) async fn event_capture() -> (
        wiremock::MockServer,
        Arc<cider_events::EventBus>,
        tokio::task::JoinHandle<()>,
    ) {
        use cider_events::{SafeWebhookUrl, Subscriber};
        // Own listener, not `MockServer::start`'s process-global pool: a pooled
        // server is recycled to the next test the moment this one drops it, so a
        // delivery still in flight when a test ends is recorded against whichever
        // capture now holds that port.
        let server = wiremock::MockServer::builder().start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .respond_with(wiremock::ResponseTemplate::new(200))
            .mount(&server)
            .await;
        let url = url::Url::parse(&format!("{}/hook", server.uri())).expect("subscriber url");
        let sub = Subscriber::new(
            "music",
            SafeWebhookUrl::from_url_trusted(url),
            None,
            vec!["cider.media.*".to_owned()],
        );
        let (bus, disp) =
            cider_events::EventBus::start(BusConfig::default(), vec![sub]).expect("event bus");
        (server, Arc::new(bus), disp)
    }

    // The metadata profiles come from the migrations.
    async fn seed_artist(storage: &Storage) -> i64 {
        seed_artist_rooted(storage, "/music").await
    }

    // Real on-disk fixtures go under the root the delete-confinement guard checks.
    async fn seed_artist_rooted(storage: &Storage, root_path: &str) -> i64 {
        let placement = Placement::seed(storage, root_path, music_quality_profile()).await;
        let metadata = storage
            .metadata_profiles()
            .list()
            .await
            .expect("metadata profiles")
            .first()
            .expect("a seeded metadata profile")
            .id;
        storage
            .artists()
            .create(&NewArtist {
                added_at: at(2),
                ..test_util::new_artist("Pink Floyd", placement, metadata)
            })
            .await
            .expect("artist")
            .id
    }

    async fn add_album_with_file(
        storage: &Storage,
        artist_id: i64,
        title: &str,
        path: &std::path::Path,
    ) -> i64 {
        let album = storage
            .albums()
            .create(&NewAlbum {
                artist_id,
                mb_id: None,
                title: title.to_owned(),
                release_type: ReleaseType::Album,
                released_at: None,
                monitored: true,
            })
            .await
            .expect("album");
        let track = storage
            .tracks()
            .create(&NewTrack {
                album_id: album.id,
                mb_id: None,
                disc_number: 1,
                track_number: 1,
                title: format!("{title} track"),
                duration_ms: Some(200_000),
            })
            .await
            .expect("track");
        storage
            .track_files()
            .insert(&cider_storage::test_util::track_file(
                track.id,
                path.to_string_lossy().into_owned(),
                1_000,
                None,
                None,
                at(3),
            ))
            .await
            .expect("track file");
        album.id
    }

    // The delete paths never read the provider; the constructor requires one.
    fn delete_collaborators(
        storage: &Storage,
    ) -> (MusicCollaborators, tokio::task::JoinHandle<()>) {
        let (bus, disp) = quiet_bus();
        (
            collaborators_with(
                storage,
                fake_provider(),
                bus,
                cider_search::AdapterCache::default(),
            ),
            disp,
        )
    }

    #[tokio::test]
    async fn artist_delete_from_disk_true_removes_track_files() {
        let TestStorage {
            storage,
            dir: _db_dir,
        } = storage().await;
        let lib = TempDir::new().expect("library dir");
        let file_path = lib.path().join("dogs.flac");
        std::fs::write(&file_path, b"audio").expect("write fixture");
        let artist_id = seed_artist_rooted(&storage, &lib.path().to_string_lossy()).await;
        add_album_with_file(&storage, artist_id, "Animals", &file_path).await;

        let (collaborators, _disp) = delete_collaborators(&storage);
        collaborators
            .delete(artist_id, true)
            .await
            .expect("delete artist");

        assert!(
            !file_path.exists(),
            "delete_from_disk must remove the artist's on-disk track files",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn the_operators_album_and_artist_deletes_record_them_as_removed() {
        let TestStorage {
            storage,
            dir: _db_dir,
        } = storage().await;
        let lib = TempDir::new().expect("library dir");
        let seeded = seed_artist_rooted(&storage, &lib.path().to_string_lossy()).await;
        let profiles = storage
            .artists()
            .by_id(seeded)
            .await
            .expect("by_id")
            .expect("the seeded artist");
        let mb_id = MbId::try_from(ARTIST_MBID).expect("artist mbid");
        let artist_id = storage
            .artists()
            .create(&NewArtist {
                mb_id: Some(mb_id.clone()),
                added_at: at(2),
                ..test_util::new_artist(
                    "Camo & Krooked",
                    Placement {
                        root_folder_id: profiles.root_folder_id,
                        quality_profile_id: profiles.quality_profile_id,
                    },
                    profiles.metadata_profile_id,
                )
            })
            .await
            .expect("artist")
            .id;
        let release_group =
            MbId::try_from("2f100bc2-c7c7-4041-a359-7bf2114edc41").expect("release group mbid");
        let album_id = storage
            .albums()
            .create(&cider_storage::NewAlbum {
                artist_id,
                mb_id: Some(release_group.clone()),
                title: "Cross the Line".to_owned(),
                release_type: cider_core::ReleaseType::Album,
                released_at: None,
                monitored: false,
            })
            .await
            .expect("album")
            .id;
        let other_group =
            MbId::try_from("7c64d89e-69c5-467a-9722-b8c6d4600dd2").expect("release group mbid");

        let (collaborators, _disp) = delete_collaborators(&storage);
        collaborators
            .delete_album(album_id, false)
            .await
            .expect("delete album");
        let album_removed = storage
            .albums()
            .is_removed(&mb_id, &release_group)
            .await
            .expect("whether the album was removed");
        collaborators
            .delete(artist_id, false)
            .await
            .expect("delete artist");

        assert_eq!(
            (true, true),
            (
                album_removed,
                storage
                    .albums()
                    .is_removed(&mb_id, &other_group)
                    .await
                    .expect("whether the album was removed"),
            ),
            "the operator's album delete records its release group, and the operator's \
             artist delete records the artist, so none of its albums is adopted automatically \
             again",
        );
        storage.close().await;
    }

    async fn album_present(storage: &Storage, album_id: i64) -> bool {
        storage
            .albums()
            .by_id(album_id)
            .await
            .expect("by_id")
            .is_some()
    }

    #[tokio::test]
    async fn delete_album_with_files_removes_disk_files() {
        let TestStorage {
            storage,
            dir: _db_dir,
        } = storage().await;
        let lib = TempDir::new().expect("library dir");
        let file_path = lib.path().join("dogs.flac");
        std::fs::write(&file_path, b"audio").expect("write fixture");
        let artist_id = seed_artist_rooted(&storage, &lib.path().to_string_lossy()).await;
        let album_id = add_album_with_file(&storage, artist_id, "Animals", &file_path).await;

        let (collaborators, _disp) = delete_collaborators(&storage);
        collaborators
            .delete_album(album_id, true)
            .await
            .expect("delete album");

        assert!(!file_path.exists(), "the on-disk track file is removed");
        assert!(
            storage
                .albums()
                .by_id(album_id)
                .await
                .expect("by_id")
                .is_none(),
            "the album row is gone",
        );
        assert!(
            storage
                .artists()
                .by_id(artist_id)
                .await
                .expect("by_id")
                .is_some(),
            "the owning artist row is untouched (cascade is downward only)",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn deleting_an_album_with_its_files_removes_its_emptied_folder_and_keeps_the_artist_folder()
     {
        let TestStorage {
            storage,
            dir: _db_dir,
        } = storage().await;
        let lib = TempDir::new().expect("library dir");
        let artist_folder = lib.path().join("Pink Floyd");
        let album_folder = artist_folder.join("Animals (1977)");
        let disc_folder = album_folder.join("CD1");
        std::fs::create_dir_all(&disc_folder).expect("disc folder");
        let file_path = disc_folder.join("01 - Dogs.flac");
        std::fs::write(&file_path, b"audio").expect("write fixture");
        let artist_id = seed_artist_rooted(&storage, &lib.path().to_string_lossy()).await;
        let album_id = add_album_with_file(&storage, artist_id, "Animals", &file_path).await;

        let (collaborators, _disp) = delete_collaborators(&storage);
        collaborators
            .delete_album(album_id, true)
            .await
            .expect("delete album");

        assert_eq!(
            (false, true),
            (album_folder.exists(), artist_folder.is_dir()),
            "the album folder and its disc folder go; the artist folder stays, even empty",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn deleting_an_artist_with_its_files_removes_the_artist_folder_it_emptied() {
        let TestStorage {
            storage,
            dir: _db_dir,
        } = storage().await;
        let lib = TempDir::new().expect("library dir");
        let artist_folder = lib.path().join("Pink Floyd");
        let animals = artist_folder.join("Animals (1977)").join("01 - Dogs.flac");
        let wall = artist_folder
            .join("The Wall (1979)")
            .join("01 - In the Flesh.flac");
        for path in [&animals, &wall] {
            std::fs::create_dir_all(path.parent().expect("album folder")).expect("album folder");
            std::fs::write(path, b"audio").expect("write fixture");
        }
        let artist_id = seed_artist_rooted(&storage, &lib.path().to_string_lossy()).await;
        add_album_with_file(&storage, artist_id, "Animals", &animals).await;
        add_album_with_file(&storage, artist_id, "The Wall", &wall).await;

        let (collaborators, _disp) = delete_collaborators(&storage);
        ArtistLibrary::delete(&collaborators, artist_id, true)
            .await
            .expect("delete artist");

        assert_eq!(
            (false, true),
            (artist_folder.exists(), lib.path().is_dir()),
            "every album folder and the artist folder go; the music root stays",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn delete_album_refuses_a_track_file_outside_every_music_root() {
        let TestStorage {
            storage,
            dir: _db_dir,
        } = storage().await;
        let lib = TempDir::new().expect("library dir");
        let outside_dir = TempDir::new().expect("outside dir");
        let outside_file = outside_dir.path().join("evil.flac");
        std::fs::write(&outside_file, b"audio").expect("write fixture");
        let artist_id = seed_artist_rooted(&storage, &lib.path().to_string_lossy()).await;
        let album_id = add_album_with_file(&storage, artist_id, "Animals", &outside_file).await;

        let (collaborators, _disp) = delete_collaborators(&storage);
        let refused = collaborators.delete_album(album_id, true).await.is_err();

        assert_eq!(
            (true, true, true),
            (
                refused,
                outside_file.exists(),
                album_present(&storage, album_id).await
            ),
            "a track file outside every music root refuses the delete: the file and the rows stay",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn delete_album_removes_no_file_while_another_lies_outside_every_music_root() {
        let TestStorage {
            storage,
            dir: _db_dir,
        } = storage().await;
        let lib = TempDir::new().expect("library dir");
        let inside = lib.path().join("dogs.flac");
        std::fs::write(&inside, b"audio").expect("write inside");
        let outside_dir = TempDir::new().expect("outside dir");
        let outside = outside_dir.path().join("sheep.flac");
        std::fs::write(&outside, b"audio").expect("write outside");
        let artist_id = seed_artist_rooted(&storage, &lib.path().to_string_lossy()).await;
        let album_id = add_album_with_file(&storage, artist_id, "Animals", &inside).await;
        let second = storage
            .tracks()
            .create(&NewTrack {
                album_id,
                mb_id: None,
                disc_number: 1,
                track_number: 2,
                title: "Sheep".to_owned(),
                duration_ms: Some(200_000),
            })
            .await
            .expect("track");
        storage
            .track_files()
            .insert(&cider_storage::test_util::track_file(
                second.id,
                outside.to_string_lossy().into_owned(),
                1_000,
                None,
                None,
                at(3),
            ))
            .await
            .expect("track file");

        let (collaborators, _disp) = delete_collaborators(&storage);
        let refused = collaborators.delete_album(album_id, true).await.is_err();

        assert_eq!(
            (true, true, true),
            (refused, inside.exists(), outside.exists()),
            "one file outside every music root refuses the whole album delete before any file goes",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_artist_delete_refused_for_one_album_removes_no_file_of_another() {
        let TestStorage {
            storage,
            dir: _db_dir,
        } = storage().await;
        let lib = TempDir::new().expect("library dir");
        let inside = lib.path().join("dogs.flac");
        std::fs::write(&inside, b"audio").expect("write inside");
        let outside_dir = TempDir::new().expect("outside dir");
        let outside = outside_dir.path().join("wall.flac");
        std::fs::write(&outside, b"audio").expect("write outside");
        let artist_id = seed_artist_rooted(&storage, &lib.path().to_string_lossy()).await;
        add_album_with_file(&storage, artist_id, "Animals", &inside).await;
        add_album_with_file(&storage, artist_id, "The Wall", &outside).await;

        let (collaborators, _disp) = delete_collaborators(&storage);
        let refused = ArtistLibrary::delete(&collaborators, artist_id, true)
            .await
            .is_err();

        assert_eq!(
            (true, true, true),
            (refused, inside.exists(), outside.exists()),
            "one file outside every music root refuses the whole artist delete before any file goes",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn delete_album_refuses_a_symlinked_parent_out_of_the_root() {
        let TestStorage {
            storage,
            dir: _db_dir,
        } = storage().await;
        let lib = TempDir::new().expect("library dir");
        // A directory OUTSIDE the root holding a file that must never be deleted.
        let outside = TempDir::new().expect("outside dir");
        let secret = outside.path().join("secret.flac");
        std::fs::write(&secret, b"audio").expect("write fixture");
        // A symlink INSIDE the root resolving to the outside dir: the stored path
        // is lexically under root but escapes through the symlinked parent.
        let link = lib.path().join("link");
        std::os::unix::fs::symlink(outside.path(), &link).expect("symlink");
        let escaping = link.join("secret.flac");
        let artist_id = seed_artist_rooted(&storage, &lib.path().to_string_lossy()).await;
        let album_id = add_album_with_file(&storage, artist_id, "Animals", &escaping).await;

        let (collaborators, _disp) = delete_collaborators(&storage);
        let refused = collaborators.delete_album(album_id, true).await.is_err();

        assert_eq!(
            (true, true),
            (refused, secret.exists()),
            "a path escaping the root through a symlinked parent refuses the delete and is not deleted",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn delete_album_is_refused_when_no_music_root_resolves() {
        let TestStorage {
            storage,
            dir: _db_dir,
        } = storage().await;
        let file_dir = TempDir::new().expect("file dir");
        let file_path = file_dir.path().join("dogs.flac");
        std::fs::write(&file_path, b"audio").expect("write fixture");
        // The one music root does not exist, so no file can be proven inside it.
        let artist_id = seed_artist_rooted(&storage, "/nonexistent-cider-root-xyz").await;
        let album_id = add_album_with_file(&storage, artist_id, "Animals", &file_path).await;

        let (collaborators, _disp) = delete_collaborators(&storage);
        let refused = collaborators.delete_album(album_id, true).await.is_err();

        assert_eq!(
            (true, true, true),
            (
                refused,
                file_path.exists(),
                album_present(&storage, album_id).await
            ),
            "with no music root that resolves the delete is refused: the file and the rows stay",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn delete_album_delete_files_false_leaves_files() {
        let TestStorage {
            storage,
            dir: _db_dir,
        } = storage().await;
        let file_dir = TempDir::new().expect("file dir");
        let file_path = file_dir.path().join("dogs.flac");
        std::fs::write(&file_path, b"audio").expect("write fixture");
        let artist_id = seed_artist(&storage).await;
        let album_id = add_album_with_file(&storage, artist_id, "Animals", &file_path).await;

        let (collaborators, _disp) = delete_collaborators(&storage);
        collaborators
            .delete_album(album_id, false)
            .await
            .expect("delete album");

        assert!(
            file_path.exists(),
            "delete_files=false must leave the on-disk file in place",
        );
        assert!(
            storage
                .albums()
                .by_id(album_id)
                .await
                .expect("by_id")
                .is_none(),
            "the album row is still removed",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn delete_album_does_not_touch_artist_or_other_albums() {
        let TestStorage {
            storage,
            dir: _db_dir,
        } = storage().await;
        let file_dir = TempDir::new().expect("file dir");
        let path_a = file_dir.path().join("animals.flac");
        let path_b = file_dir.path().join("wall.flac");
        std::fs::write(&path_a, b"audio").expect("write a");
        std::fs::write(&path_b, b"audio").expect("write b");
        let artist_id = seed_artist_rooted(&storage, &file_dir.path().to_string_lossy()).await;
        let album_a = add_album_with_file(&storage, artist_id, "Animals", &path_a).await;
        let album_b = add_album_with_file(&storage, artist_id, "The Wall", &path_b).await;

        let (collaborators, _disp) = delete_collaborators(&storage);
        collaborators
            .delete_album(album_a, true)
            .await
            .expect("delete album a");

        assert!(
            storage
                .albums()
                .by_id(album_b)
                .await
                .expect("by_id")
                .is_some(),
            "the sibling album survives",
        );
        assert!(
            storage
                .artists()
                .by_id(artist_id)
                .await
                .expect("by_id")
                .is_some(),
            "the owning artist survives",
        );
        assert!(path_b.exists(), "the sibling album's file is untouched");
        storage.close().await;
    }

    #[tokio::test]
    async fn delete_album_unknown_is_album_not_found() {
        let TestStorage {
            storage,
            dir: _db_dir,
        } = storage().await;
        let (collaborators, _disp) = delete_collaborators(&storage);
        let err = collaborators
            .delete_album(9999, true)
            .await
            .expect_err("unknown album");
        assert!(matches!(err, ImportError::AlbumNotFound { .. }));
        storage.close().await;
    }

    // For the wrong-album ignore case.
    const OTHER_RG: &str = "11111111-1111-4111-8111-111111111111";

    // The returned folder is not created; a test that needs it creates it.
    async fn seed_rescan_album(
        storage: &Storage,
        root: &str,
        tracks: &[(u16, &str)],
    ) -> (i64, std::path::PathBuf) {
        let placement = Placement::seed(storage, root, music_quality_profile()).await;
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
                mb_id: Some(MbId::try_from(ARTIST_MBID).expect("artist mbid")),
                added_at: at(2),
                ..test_util::new_artist("Pink Floyd", placement, metadata)
            })
            .await
            .expect("artist");
        let album = storage
            .albums()
            .create(&NewAlbum {
                artist_id: artist.id,
                mb_id: Some(MbId::try_from(ALBUM_RG).expect("rg mbid")),
                title: "Animals".to_owned(),
                release_type: ReleaseType::Album,
                released_at: Some(at(year_secs(1977))),
                monitored: true,
            })
            .await
            .expect("album");
        for (number, title) in tracks {
            storage
                .tracks()
                .create(&NewTrack {
                    album_id: album.id,
                    mb_id: None,
                    disc_number: 1,
                    track_number: *number,
                    title: (*title).to_owned(),
                    duration_ms: Some(200_000),
                })
                .await
                .expect("track");
        }
        let folder = cider_import::album_destination_dir(
            std::path::Path::new(root),
            "Pink Floyd",
            "Animals",
            Some(1977),
            false,
            None,
        );
        (album.id, folder)
    }

    async fn only_track(storage: &Storage, album_id: i64) -> cider_core::Track {
        storage
            .tracks()
            .by_album(album_id)
            .await
            .expect("tracks")
            .into_iter()
            .next()
            .expect("one track")
    }

    #[tokio::test]
    async fn rescan_adds_row_for_untracked_matching_file() {
        let TestStorage {
            storage,
            dir: _db_dir,
        } = storage().await;
        let lib = TempDir::new().expect("lib dir");
        let root = lib.path().to_string_lossy().into_owned();
        let (album_id, folder) = seed_rescan_album(&storage, &root, &[(1, "Dogs")]).await;
        // A tagged file matching the album (release group) + track, no row yet.
        let file = folder.join("01 - Dogs.flac");
        write_flac(&file, 1, "Dogs", ALBUM_RG);

        let summary = cider_import::rescan_album(&storage, album_id, at(10_000))
            .await
            .expect("rescan");
        assert_eq!(1, summary.added, "the untracked matching file is added");
        let track = only_track(&storage, album_id).await;
        let files = storage
            .track_files()
            .by_track(track.id)
            .await
            .expect("files");
        assert_eq!(1, files.len(), "a row now backs the track");
        assert_eq!(
            file.to_string_lossy(),
            files[0].path,
            "the row points at the file in place (no move)",
        );
        assert!(file.exists(), "the audio file stays where it was");
        storage.close().await;
    }

    #[tokio::test]
    async fn the_boot_recording_reports_each_artist_it_recorded_a_file_for_once() {
        let TestStorage {
            storage,
            dir: _db_dir,
        } = storage().await;
        let lib = TempDir::new().expect("lib dir");
        let root = lib.path().to_string_lossy().into_owned();
        let tracks = [(1, "Pigs"), (2, "Dogs"), (3, "Sheep")];
        let (album_id, folder) = seed_rescan_album(&storage, &root, &tracks).await;
        let stream = media_files::flac(Duration::from_secs(200), 16, 44_100).expect("a stream");
        for (number, title) in tracks {
            write_flac_stream(
                &folder.join(format!("{number:02} - {title}.flac")),
                &stream,
                u32::from(number),
                title,
                ALBUM_RG,
            );
        }
        let held = only_track(&storage, album_id).await;
        storage
            .track_files()
            .insert(&NewTrackFile {
                track_id: held.id,
                path: folder.join("01 - Pigs.flac").display().to_string(),
                size_bytes: 1,
                quality: Some(QualityTier::Flac),
                parsed: None,
                imported_at: at(100),
                grab_id: None,
            })
            .await
            .expect("record the first file");
        let artist_id = storage
            .albums()
            .by_id(album_id)
            .await
            .expect("album read")
            .expect("the seeded album")
            .artist_id;
        let (bus, _disp) = quiet_bus();
        let collaborators =
            collaborators_with(&storage, fake_provider(), bus, AdapterCache::default());
        let (first, second) = (RecordingLibrary::default(), RecordingLibrary::default());

        collaborators
            .record_unrecorded_files(&first, at(5_000))
            .await;
        collaborators
            .record_unrecorded_files(&second, at(6_000))
            .await;

        assert_eq!(
            (
                3,
                vec![LibraryChange::new(
                    MediaType::Music,
                    LibraryChangeAction::Changed,
                    artist_id,
                )],
                Vec::new(),
            ),
            (
                storage
                    .track_files()
                    .all_paths()
                    .await
                    .expect("paths")
                    .len(),
                first.told(),
                second.told(),
            ),
            "two files recorded on one album tell open lists of its artist once, and a run that \
             records nothing tells them nothing",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn the_boot_rejudge_reports_each_artist_it_changed_once() {
        let TestStorage {
            storage,
            dir: _db_dir,
        } = storage().await;
        let lib = TempDir::new().expect("lib dir");
        let root = lib.path().to_string_lossy().into_owned();
        let (album_id, folder) = seed_rescan_album(&storage, &root, &[(1, "Pigs")]).await;
        let path = folder.join("01 - Pigs.flac");
        let stream = media_files::flac(Duration::from_secs(230), 16, 44_100).expect("a stream");
        write_flac_stream(&path, &stream, 1, "Sheep", ALBUM_RG);
        let grab = storage
            .grab_history()
            .insert(&cider_storage::NewGrab {
                media_target: Some(cider_storage::GrabTarget {
                    kind: cider_core::GrabTargetKind::Album,
                    id: album_id,
                }),
                status: cider_core::GrabStatus::Imported,
                ..test_util::new_grab("animals", "Animals", 50)
            })
            .await
            .expect("grab");
        storage
            .track_files()
            .insert(&NewTrackFile {
                track_id: only_track(&storage, album_id).await.id,
                path: path.display().to_string(),
                size_bytes: 1,
                quality: Some(QualityTier::Flac),
                parsed: None,
                imported_at: at(100),
                grab_id: Some(grab.id),
            })
            .await
            .expect("record the file");
        let artist_id = storage
            .albums()
            .by_id(album_id)
            .await
            .expect("album read")
            .expect("the seeded album")
            .artist_id;
        let (bus, _disp) = quiet_bus();
        let provider = fake_provider()
            .with_release_group_listings(&MbId::try_from(ALBUM_RG).expect("rg mbid"), Vec::new());
        let collaborators = collaborators_with(&storage, provider, bus, AdapterCache::default());
        let (first, second) = (RecordingLibrary::default(), RecordingLibrary::default());
        let stopping = std::sync::atomic::AtomicBool::new(false);

        collaborators
            .rejudge_recorded_files(&first, None, &stopping, at(5_000))
            .await;
        collaborators
            .rejudge_recorded_files(&second, None, &stopping, at(6_000))
            .await;

        assert_eq!(
            (
                vec![LibraryChange::new(
                    MediaType::Music,
                    LibraryChangeAction::Changed,
                    artist_id,
                )],
                Vec::new(),
            ),
            (first.told(), second.told()),
            "a file set aside tells open lists of its artist once, and a run that changes \
             nothing tells them nothing",
        );
        storage.close().await;
    }

    // The scan's adoptions share the rescan's lock, so neither settles a copy
    // the other is placing.
    #[tokio::test]
    async fn rescan_waits_for_a_running_scan_settle() {
        let TestStorage {
            storage,
            dir: _db_dir,
        } = storage().await;
        let lib = TempDir::new().expect("lib dir");
        let root = lib.path().to_string_lossy().into_owned();
        let (album_id, folder) = seed_rescan_album(&storage, &root, &[(1, "Dogs")]).await;
        write_flac(&folder.join("01 - Dogs.flac"), 1, "Dogs", ALBUM_RG);
        let (bus, _disp) = quiet_bus();
        let collaborators = Arc::new(collaborators_with(
            &storage,
            fake_provider(),
            bus,
            AdapterCache::default(),
        ));
        let adoptions = collaborators.adoptions();
        let settling = adoptions.turn().await;

        let rescan = tokio::spawn({
            let collaborators = Arc::clone(&collaborators);
            async move { collaborators.refresh_album(album_id).await }
        });
        for _ in 0..100 {
            tokio::task::yield_now().await;
        }
        let waited = !rescan.is_finished();
        drop(settling);
        let summary = rescan
            .await
            .expect("the rescan task joins")
            .expect("the rescan runs");

        assert_eq!(
            (true, 1),
            (waited, summary.added),
            "the rescan waits for the turn the scan holds, then runs",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn rescan_ignores_file_matching_a_different_album() {
        let TestStorage {
            storage,
            dir: _db_dir,
        } = storage().await;
        let lib = TempDir::new().expect("lib dir");
        let root = lib.path().to_string_lossy().into_owned();
        let (album_id, folder) = seed_rescan_album(&storage, &root, &[(1, "Dogs")]).await;
        // A file whose release-group tag names a DIFFERENT album → identity fails.
        let stray = folder.join("01 - Stray.flac");
        write_flac(&stray, 1, "Stray", OTHER_RG);

        let summary = cider_import::rescan_album(&storage, album_id, at(10_000))
            .await
            .expect("rescan");
        assert_eq!(0, summary.added, "a wrong-album file is not added");
        assert!(summary.ignored >= 1, "the stray file is ignored");
        let track = only_track(&storage, album_id).await;
        assert!(
            storage
                .track_files()
                .by_track(track.id)
                .await
                .expect("files")
                .is_empty(),
            "no row was added for the stray file",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn rescan_is_idempotent() {
        let TestStorage {
            storage,
            dir: _db_dir,
        } = storage().await;
        let lib = TempDir::new().expect("lib dir");
        let root = lib.path().to_string_lossy().into_owned();
        let (album_id, folder) = seed_rescan_album(&storage, &root, &[(1, "Dogs")]).await;
        write_flac(&folder.join("01 - Dogs.flac"), 1, "Dogs", ALBUM_RG);

        let first = cider_import::rescan_album(&storage, album_id, at(10_000))
            .await
            .expect("first rescan");
        assert_eq!(1, first.added, "the first rescan adds the file");
        let second = cider_import::rescan_album(&storage, album_id, at(10_001))
            .await
            .expect("second rescan");
        assert_eq!(0, second.added, "the second rescan adds nothing");
        assert_eq!(0, second.pruned, "the second rescan prunes nothing");
        storage.close().await;
    }

    #[tokio::test]
    async fn rescan_unknown_album_is_album_not_found() {
        let TestStorage {
            storage,
            dir: _db_dir,
        } = storage().await;
        let err = cider_import::rescan_album(&storage, 9999, at(10_000))
            .await
            .expect_err("unknown album");
        assert!(matches!(err, ImportError::AlbumNotFound { .. }));
        storage.close().await;
    }

    pub(in crate::music) async fn grab_status(storage: &Storage, external_id: &str) -> GrabStatus {
        storage
            .grab_history()
            .by_external_id(external_id)
            .await
            .expect("grab lookup")
            .expect("grab row")
            .status
    }

    pub(in crate::music) async fn album_grab_id(storage: &Storage, handle: &str) -> i64 {
        storage
            .grab_history()
            .by_external_id(handle)
            .await
            .expect("grab lookup")
            .expect("grab row")
            .id
    }

    pub(in crate::music) async fn insert_album_grab(
        storage: &Storage,
        album_id: i64,
        external_id: &str,
        status: GrabStatus,
    ) {
        storage
            .grab_history()
            .insert(&cider_storage::NewGrab {
                external_id: Some(external_id.to_owned()),
                media_target: Some(cider_storage::GrabTarget {
                    kind: cider_core::GrabTargetKind::Album,
                    id: album_id,
                }),
                status,
                ..test_util::new_grab(&format!("rid-{external_id}"), "Pink Floyd - Animals", 100)
            })
            .await
            .expect("grab");
    }

    pub(in crate::music) async fn seed_populated_album() -> (
        Storage,
        i64,
        Vec<cider_core::Track>,
        FakeMusicMetadataProvider,
        (TempDir, TempDir),
    ) {
        let lib = TempDir::new().expect("library dir");
        let root = lib.path().to_string_lossy().into_owned();
        let TestStorage {
            storage,
            dir: db_dir,
        } = storage().await;
        let album_id = seed_artist_and_album(&storage, &root).await;
        let provider = provider_with_tracks(vec![
            track_meta(1, 1, "Pigs on the Wing 1"),
            track_meta(1, 2, "Dogs"),
        ]);
        let _ = super::refresh_once(&storage, &provider, &NoopLibraryPublisher, at(10_000)).await;
        let tracks = storage.tracks().by_album(album_id).await.expect("tracks");
        (storage, album_id, tracks, provider, (lib, db_dir))
    }

    pub(in crate::music) fn collaborators(
        storage: &Storage,
        provider: FakeMusicMetadataProvider,
    ) -> Arc<MusicCollaborators> {
        let (bus, _disp) = quiet_bus();
        Arc::new(collaborators_with(
            storage,
            provider,
            bus,
            cider_search::AdapterCache::default(),
        ))
    }

    // The collaborators over `provider`, `bus` and `cache`, with no media server.
    pub(in crate::music) fn collaborators_with(
        storage: &Storage,
        provider: impl super::MusicMetadataProviderCore + 'static,
        bus: Arc<EventBus>,
        cache: AdapterCache,
    ) -> MusicCollaborators {
        MusicCollaborators::new(storage.clone(), Box::new(provider), bus, None, None, cache)
    }

    pub(in crate::music) async fn refused_download(
        storage: &Storage,
        album_id: i64,
        client: &cider_test_support::FakeDownloadClient,
        external_id: &str,
    ) -> TempDir {
        insert_album_grab(storage, album_id, external_id, GrabStatus::Failed).await;
        let release = instrumental_edition(&[
            (1, "Pigs on the Wing 1 (Instrumental)"),
            (2, "Dogs (Instrumental)"),
        ]);
        client.add_completed(external_id, "Animals (Instrumentals)", release.1);
        release.0
    }

    // A hold an older cider wrote on download `external_id` of client 1.
    pub(in crate::music) async fn hold(storage: &Storage, external_id: &str) {
        let grab_id = album_grab_id(storage, external_id).await;
        cider_storage::test_util::hold_download(storage, 1, external_id, grab_id, 1_000).await;
    }

    pub(in crate::music) async fn held_download(
        storage: &Storage,
        album_id: i64,
        client: &cider_test_support::FakeDownloadClient,
        external_id: &str,
    ) -> TempDir {
        let release = refused_download(storage, album_id, client, external_id).await;
        hold(storage, external_id).await;
        release
    }

    pub(in crate::music) async fn grab_of(
        storage: &Storage,
        external_id: &str,
    ) -> cider_storage::GrabRecord {
        storage
            .grab_history()
            .by_external_id(external_id)
            .await
            .expect("grab lookup")
            .expect("grab row")
    }

    pub(in crate::music) fn mapped(
        files: &[cider_import::music::DownloadFile],
        index: usize,
        track_id: i64,
    ) -> cider_import::music::FileMapping {
        cider_import::music::FileMapping {
            index,
            token: files[index].token.clone(),
            track_id,
        }
    }

    #[tokio::test]
    async fn a_manual_import_that_fails_part_way_settles_the_grab_for_what_landed() {
        let (storage, album_id, tracks, provider, _dirs) = seed_populated_album().await;
        insert_album_grab(&storage, album_id, "hash-manual", GrabStatus::Grabbed).await;
        let release = instrumental_edition(&[
            (1, "Pigs on the Wing 1 (Instrumental)"),
            (2, "Dogs (Instrumental)"),
        ]);
        let client = cider_test_support::FakeDownloadClient::new();
        client.add_completed("hash-manual", "Animals (Instrumentals)", release.1.clone());
        client.set_default_save_path(release.0.path().to_path_buf());
        let collaborators = collaborators(&storage, provider);
        let grab = grab_of(&storage, "hash-manual").await;
        let files = super::manual_import::files_with_client(
            &collaborators,
            &client,
            album_id,
            "hash-manual",
        )
        .await
        .expect("listing");
        cider_test_support::fail_inserts_matching(
            &storage,
            "track_files",
            "track_id",
            tracks[1].id,
        )
        .await;

        let outcome = super::manual_import::import_with_client(
            &collaborators,
            &client,
            album_id,
            &grab,
            &super::DownloadKey::of_grab(&grab).expect("the grab names its download"),
            &[
                mapped(&files, 0, tracks[0].id),
                mapped(&files, 1, tracks[1].id),
            ],
            Timestamp::now(),
        )
        .await;

        assert_eq!(
            (true, GrabStatus::Imported, vec![Some(grab.id)]),
            (
                outcome.is_err(),
                grab_status(&storage, "hash-manual").await,
                storage
                    .track_files()
                    .by_track(tracks[0].id)
                    .await
                    .expect("track files")
                    .into_iter()
                    .map(|file| file.grab_id)
                    .collect::<Vec<_>>(),
            ),
            "the failed landing is reported; the file before it stays landed and its grab \
             settles as imported",
        );
        storage.close().await;
    }

    async fn qbit_listing(
        save_dir: &std::path::Path,
        content_path: &std::path::Path,
    ) -> wiremock::MockServer {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                    "hash": cider_test_support::mocks::QBIT_INFO_HASH,
                    "name": "Animals (Instrumentals)",
                    "category": cider_download::CIDER_CATEGORY,
                    "progress": 1.0_f32,
                    "state": "uploading",
                    "size": 1_u64,
                    "downloaded": 1_u64,
                    "dlspeed": 0_u64,
                    "eta": -1_i64,
                    "save_path": save_dir,
                    "content_path": content_path,
                }])),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v2/app/defaultSavePath"))
            .respond_with(
                ResponseTemplate::new(200).set_body_string(save_dir.to_string_lossy().into_owned()),
            )
            .mount(&server)
            .await;
        server
    }

    async fn qbit_row(storage: &Storage, name: &str, url: &str, enabled: bool) -> i64 {
        storage
            .download_clients()
            .create(&cider_storage::NewDownloadClient {
                enabled,
                ..test_util::new_download_client(name, DownloadClientKind::Qbittorrent, url)
            })
            .await
            .expect("download client")
            .id
    }

    // The grab is stored failed.
    async fn grab_on(
        storage: &Storage,
        client: i64,
        album_id: i64,
        external_id: Option<&str>,
        grabbed_at: i64,
    ) -> i64 {
        storage
            .grab_history()
            .insert(&cider_storage::NewGrab {
                download_client: client,
                external_id: external_id.map(str::to_owned),
                media_target: Some(cider_storage::GrabTarget {
                    kind: cider_core::GrabTargetKind::Album,
                    id: album_id,
                }),
                status: GrabStatus::Failed,
                ..test_util::new_grab(
                    &format!("rid-{client}-{grabbed_at}"),
                    "Pink Floyd - Animals (Instrumentals)",
                    grabbed_at,
                )
            })
            .await
            .expect("grab")
            .id
    }

    // The fail-closed egress default refuses the loopback wiremock servers.
    fn loopback_collaborators(
        storage: &Storage,
        provider: FakeMusicMetadataProvider,
    ) -> Arc<MusicCollaborators> {
        let (bus, _disp) = quiet_bus();
        Arc::new(collaborators_with(
            storage,
            provider,
            bus,
            cider_search::AdapterCache::with_policy(EgressPolicy::new(true)),
        ))
    }

    #[tokio::test]
    async fn the_manual_import_reaches_only_the_albums_own_grabs_on_an_enabled_client() {
        let (storage, album_id, tracks, provider, _dirs) = seed_populated_album().await;
        let release = instrumental_edition(&[
            (1, "Pigs on the Wing 1 (Instrumental)"),
            (2, "Dogs (Instrumental)"),
        ]);
        let qbit = qbit_listing(release.0.path(), &release.1).await;
        let enabled = qbit_row(&storage, "qbit", &qbit.uri(), true).await;
        let disabled = qbit_row(&storage, "qbit-off", &qbit.uri(), false).await;
        let artist_id = storage
            .albums()
            .by_id(album_id)
            .await
            .expect("album lookup")
            .expect("album")
            .artist_id;
        let other_album = storage
            .albums()
            .create(&NewAlbum {
                artist_id,
                mb_id: None,
                title: "Meddle".to_owned(),
                release_type: ReleaseType::Album,
                released_at: None,
                monitored: true,
            })
            .await
            .expect("another album")
            .id;
        let hash = Some(cider_test_support::mocks::QBIT_INFO_HASH);
        let own = grab_on(&storage, enabled, album_id, hash, 100).await;
        let unreachable = [
            grab_on(&storage, enabled, other_album, hash, 101).await,
            grab_on(&storage, enabled, album_id, None, 102).await,
            grab_on(&storage, disabled, album_id, hash, 103).await,
            grab_on(&storage, disabled + 1, album_id, hash, 104).await,
        ];
        let collaborators = loopback_collaborators(&storage, provider);

        let files = super::manual_import::files(&collaborators, album_id, own)
            .await
            .expect("the album's own download lists");
        let mut not_found = Vec::new();
        for grab_id in unreachable {
            let listed = super::manual_import::files(&collaborators, album_id, grab_id).await;
            let imported = super::manual_import::import(
                &collaborators,
                album_id,
                grab_id,
                &[mapped(&files, 0, tracks[0].id)],
                Timestamp::now(),
            )
            .await;
            not_found.push((
                matches!(listed, Err(ImportError::DownloadItemNotFound { .. })),
                matches!(imported, Err(ImportError::DownloadItemNotFound { .. })),
            ));
        }
        let landed = super::manual_import::import(
            &collaborators,
            album_id,
            own,
            &[mapped(&files, 0, tracks[0].id)],
            Timestamp::now(),
        )
        .await
        .expect("the album's own download imports");

        assert_eq!(
            (
                2,
                vec![(true, true); 4],
                vec![cider_import::music::MappedOutcome::Imported],
            ),
            (
                files.len(),
                not_found,
                landed
                    .into_iter()
                    .map(|file| file.outcome)
                    .collect::<Vec<_>>(),
            ),
            "another album's grab, a grab with no handle and a grab on a disabled or \
             deleted client are not found; the album's own grab lists and imports",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn the_albums_downloads_merge_every_enabled_client_newest_grab_first() {
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
        let first = instrumental_edition(&[(1, "Pigs on the Wing 1 (Instrumental)")]);
        let second = instrumental_edition(&[(2, "Dogs (Instrumental)")]);
        let older = qbit_listing(first.0.path(), &first.1).await;
        let newer = qbit_listing(second.0.path(), &second.1).await;
        let broken = MockServer::start().await;
        Mock::given(wiremock::matchers::any())
            .respond_with(ResponseTemplate::new(500))
            .mount(&broken)
            .await;
        let hash = Some(cider_test_support::mocks::QBIT_INFO_HASH);
        let older_client = qbit_row(&storage, "qbit-a", &older.uri(), true).await;
        let newer_client = qbit_row(&storage, "qbit-b", &newer.uri(), true).await;
        let broken_client = qbit_row(&storage, "qbit-c", &broken.uri(), true).await;
        let from_older = grab_on(&storage, older_client, album_id, hash, 100).await;
        let from_newer = grab_on(&storage, newer_client, album_id, hash, 200).await;
        grab_on(&storage, broken_client, album_id, hash, 300).await;
        let collaborators = loopback_collaborators(&storage, provider);

        let listed: Vec<i64> = super::manual_import::downloads(&collaborators, album_id)
            .await
            .expect("downloads")
            .into_iter()
            .map(|download| download.grab_id)
            .collect();

        assert_eq!(
            vec![from_newer, from_older],
            listed,
            "both readable clients' downloads are listed, the newer grab first; the \
             unreadable client's is not",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_manual_import_waits_seconds_for_a_client_that_never_answers() {
        use std::time::Duration;

        use wiremock::{Mock, MockServer, Request, ResponseTemplate};

        use crate::search_budget;

        // Past the 5 s a prompt read gives a client.
        const PAST_THE_LIMIT: Duration = Duration::from_secs(6);
        const CLIENTS_OWN_LIMIT: Duration = Duration::from_secs(10);
        let (storage, album_id, _tracks, provider, _dirs) = seed_populated_album().await;
        let edition = instrumental_edition(&[(1, "Pigs on the Wing 1 (Instrumental)")]);
        let (asked, mut asks) = tokio::sync::mpsc::unbounded_channel();
        // Asked only once the queue was read, so no limit runs on this client
        // any more when the clock moves.
        let queue_was_read = asked.clone();
        let save_dir = edition.0.path().display().to_string();
        let answering = qbit_listing(edition.0.path(), &edition.1).await;
        Mock::given(wiremock::matchers::path("/api/v2/app/defaultSavePath"))
            .respond_with(move |_request: &Request| {
                queue_was_read.send(()).ok();
                ResponseTemplate::new(200).set_body_string(save_dir.clone())
            })
            .with_priority(1)
            .mount(&answering)
            .await;
        let hanging = MockServer::start().await;
        Mock::given(wiremock::matchers::any())
            .respond_with(move |_request: &Request| {
                asked.send(()).ok();
                ResponseTemplate::new(200).set_delay(Duration::from_hours(1))
            })
            .mount(&hanging)
            .await;
        let hash = Some(cider_test_support::mocks::QBIT_INFO_HASH);
        let hangs = qbit_row(&storage, "Hangs", &hanging.uri(), true).await;
        let answers = qbit_row(&storage, "Answers", &answering.uri(), true).await;
        let on_hanging = grab_on(&storage, hangs, album_id, hash, 200).await;
        let on_answering = grab_on(&storage, answers, album_id, hash, 100).await;
        let collaborators = loopback_collaborators(&storage, provider);

        let _frozen = search_budget::test::freeze_clock();
        let (listed, refused) = search_budget::test::step_once_asked(
            tokio::time::timeout(CLIENTS_OWN_LIMIT, async {
                tokio::join!(
                    super::manual_import::downloads(&collaborators, album_id),
                    super::manual_import::files(&collaborators, album_id, on_hanging),
                )
            }),
            &mut asks,
            3,
            PAST_THE_LIMIT,
        )
        .await
        .expect("both answer within seconds");

        let silence = format!(
            "No answer from {}. Is qBittorrent running there? If cider runs in Docker, use the \
             server's network address.",
            hanging.address(),
        );
        assert_eq!(
            (vec![on_answering], Some(silence)),
            (
                listed
                    .expect("the downloads are listed")
                    .into_iter()
                    .map(|download| download.grab_id)
                    .collect::<Vec<_>>(),
                refused.err().and_then(|err| err.download_silence()),
            ),
            "the answering client's download is listed; the other's is refused in a Test's words",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_albums_readable_downloads_are_its_grabs_still_on_the_client() {
        let (storage, album_id, _tracks, _provider, _dirs) = seed_populated_album().await;
        let client = cider_test_support::FakeDownloadClient::new();
        let _refused = refused_download(&storage, album_id, &client, "hash-refused").await;
        for (external_id, status) in [
            ("hash-gone", GrabStatus::Failed),
            ("hash-done", GrabStatus::Imported),
            ("hash-done", GrabStatus::Grabbed),
        ] {
            insert_album_grab(&storage, album_id, external_id, status).await;
        }
        let done = TempDir::new().expect("download");
        client.add_completed("hash-done", "Animals", done.path().to_path_buf());
        let grabs = storage
            .grab_history()
            .for_target(cider_core::GrabTargetKind::Album, album_id)
            .await
            .expect("grabs");
        let queue = cider_download::DownloadClient::queue(&client)
            .await
            .expect("queue");

        let listed: Vec<i64> = super::manual_import::readable_downloads(1, &queue, &grabs)
            .into_iter()
            .map(|download| download.grab_id)
            .collect();

        let newest_done = grabs
            .iter()
            .find(|grab| grab.external_id.as_deref() == Some("hash-done"))
            .expect("a grab of hash-done")
            .id;
        assert_eq!(
            vec![newest_done, album_grab_id(&storage, "hash-refused").await],
            listed,
            "each completed download is listed once under its newest grab, a refused one \
             as well; the gone one is not",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn startup_expires_only_an_older_matchers_unmatched_entries() {
        let (storage, album_id, _tracks, _provider, _dirs) = seed_populated_album().await;
        for (external_id, kind) in [
            (
                "hash-old",
                BlocklistKind::Matcher {
                    version: MatcherVersion::new(cider_import::MATCHER_VERSION - 1),
                },
            ),
            (
                "hash-current",
                BlocklistKind::Matcher {
                    version: MatcherVersion::new(cider_import::MATCHER_VERSION),
                },
            ),
            ("hash-stalled", BlocklistKind::Temporary),
        ] {
            insert_album_grab(&storage, album_id, external_id, GrabStatus::Grabbed).await;
            let grab = storage
                .grab_history()
                .by_external_id(external_id)
                .await
                .expect("grab lookup")
                .expect("grab row");
            storage
                .blocklist()
                .insert_for_grab(&grab, "a reason", Timestamp::now().as_second(), kind)
                .await
                .expect("blocklist");
        }

        crate::reconcile::expire_blocklist(&storage, Timestamp::now()).await;

        let kept: Vec<String> = storage
            .blocklist()
            .list()
            .await
            .expect("blocklist")
            .into_iter()
            .map(|entry| entry.release_id)
            .collect();
        assert_eq!(
            vec!["rid-hash-stalled".to_owned(), "rid-hash-current".to_owned()],
            kept,
            "only the older matcher's refusal expires",
        );
        storage.close().await;
    }

    // No release-group tag, so the fallback title check decides each file.
    pub(in crate::music) fn instrumental_edition(
        files: &[(u32, &str)],
    ) -> (TempDir, std::path::PathBuf) {
        let dl = TempDir::new().expect("download dir");
        let release = dl.path().join("Animals (Edition) [FLAC]");
        std::fs::create_dir_all(&release).expect("mkdir release");
        for &(track, title) in files {
            write_plain_flac(
                &release.join(format!("{track:02} {title}.flac")),
                track,
                title,
            );
        }
        (dl, release)
    }

    pub(in crate::music) fn write_plain_flac(path: &std::path::Path, track: u32, title: &str) {
        use lofty::config::WriteOptions;
        use lofty::prelude::{Accessor as _, TagExt as _};
        use lofty::tag::{Tag, TagType};
        std::fs::write(path, media_files::bare_flac()).expect("write minimal flac");
        let mut tag = Tag::new(TagType::VorbisComments);
        tag.set_track(track);
        tag.set_title(title.to_owned());
        tag.save_to_path(path, WriteOptions::default())
            .expect("save flac tags");
    }
}
