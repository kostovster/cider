//! Music search/grab loop — the proactive acquisition leg of the music
//! library, driven by the shared acquisition engine.
//!
//! On a fixed interval, find every monitored album that has tracks but no files
//! yet and grab a matching release for it, throttled by the artist's
//! `last_search_at` so a perennially-unavailable album is not re-searched on
//! every short tick.
//!
//! A re-opened album is searched again, and the search finds the release it
//! already tried. When the running matcher ([`cider_import::MATCHER_VERSION`])
//! judged that release for the album — imported it, or retired it for importing
//! nothing — grabbing it again would download the same files for the same
//! verdict, so the engine passes over it for the next candidate. A newer matcher
//! judges every release afresh.

use std::collections::BTreeMap;
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use jiff::{SignedDuration, Timestamp};

use cider_core::{
    Album, Artist, GrabTargetKind, QualityProfile, SearchTurn, SearchedItem, Sought, Track,
};
use cider_download::{FileSelection, ReleaseUrlKind};
use cider_events::EventBus;
use cider_import::ImportError;
use cider_import::music::NameRule;
use cider_import::reference;
use cider_search::{
    AlbumCandidates, CandidatesFor, ClientRouter, Diagnosed, JudgedReleases, PushTarget,
    ReleaseView, SearchService,
};
use cider_storage::{
    ActivitySubject, AlbumEntry, AlbumTracks, ConsecutiveFailures, EntryGrab, GrabTarget,
    MatcherVersion, RetryScope, SearchCycle, SearchEnd, Storage, WebhooksSettings,
};
use tokio::sync::Notify;

use super::fill::{NameHolders, TrackFillAcquisition};
use super::{MusicCollaborators, album_query};
use crate::acquire;
use crate::acquire::StoredClients;
use crate::acquire::engine;
use crate::acquire::query::{self, SearchCategories};
use crate::acquire::strategy::{
    Candidate, MatchPolicy, MediaAcquisition, PlanOutcome, TickMetrics,
};
use crate::search_budget;

/// Auto-grab every monitored, file-less album of ONE artist right now, without the
/// recheck throttle (an explicit operator action always searches) but still gated on the
/// wanted predicate, so only wanted albums are auto-grabbed. Returns the run tally.
/// An inputs error (a missing quality profile, or a wanted / plan read failure)
/// surfaces as `errored: 1`.
pub async fn search_artist_missing_now(
    collaborators: &MusicCollaborators,
    clients: &Arc<dyn ClientRouter>,
    artist: &Artist,
    now: Timestamp,
) -> cider_api::SearchMissingSummary {
    search_missing_in(collaborators, clients, artist, AlbumSelection::Every, now).await
}

/// Auto-grab album `album_id` of `artist` right now if it is wanted, returning
/// the run tally.
pub async fn search_album_missing_now(
    collaborators: &MusicCollaborators,
    clients: &Arc<dyn ClientRouter>,
    artist: &Artist,
    album_id: i64,
    now: Timestamp,
) -> cider_api::SearchMissingSummary {
    search_missing_in(
        collaborators,
        clients,
        artist,
        AlbumSelection::One(album_id),
        now,
    )
    .await
}

async fn search_missing_in(
    collaborators: &MusicCollaborators,
    clients: &Arc<dyn ClientRouter>,
    artist: &Artist,
    albums: AlbumSelection,
    now: Timestamp,
) -> cider_api::SearchMissingSummary {
    let strategy = MusicAcquisition {
        albums,
        ..MusicAcquisition::new(collaborators, clients)
    };
    match engine::run_search_missing(
        &strategy,
        artist,
        engine::advancing_from(now),
        search_budget::SEARCH_MONITORED_BUDGET,
    )
    .await
    {
        Ok(metrics) => metrics.into_summary(),
        Err(err) => {
            tracing::warn!(artist_id = artist.id, error = %err, "music search-missing failed for an artist");
            cider_api::SearchMissingSummary::errored()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AlbumSelection {
    Every,
    One(i64),
}

impl AlbumSelection {
    const fn includes(self, album_id: i64) -> bool {
        match self {
            Self::Every => true,
            Self::One(id) => id == album_id,
        }
    }
}

// A sub-scope's search narrows its torrent results to the album's own releases itself — the name rule, then the file list, which a synchronous predicate cannot fetch — before the artist-pack fallback decides whether it found anything.
struct MusicAcquisition<'a> {
    collaborators: &'a MusicCollaborators,
    clients: Arc<dyn ClientRouter>,
    albums: AlbumSelection,
    // How each album's recorded search weighs on its empty count, weighed when
    // the loop stamps it; search-missing stamps nothing, so it weighs none.
    empty_searches: Mutex<BTreeMap<i64, SearchCycle>>,
}

impl<'a> MusicAcquisition<'a> {
    fn new(collaborators: &'a MusicCollaborators, clients: &Arc<dyn ClientRouter>) -> Self {
        Self {
            collaborators,
            clients: Arc::clone(clients),
            albums: AlbumSelection::Every,
            empty_searches: Mutex::new(BTreeMap::new()),
        }
    }

    // A search whose every copy is refused for its names found nothing
    // acceptable, whatever its torrents' names said.
    async fn landable(
        &self,
        sub: &AlbumSub,
        found: AlbumCandidates,
    ) -> Result<Diagnosed<PlanOutcome>, ImportError> {
        let candidates = found.kept.len();
        let kept = self.free_to_land(sub, found.kept).await?;
        let value = if kept.is_empty() && 0 < candidates {
            PlanOutcome::NoneAcceptable { candidates }
        } else {
            album_search_outcome(
                kept,
                found.found,
                found.named,
                found.refused,
                found.sample_titles,
            )
        };
        Ok(Diagnosed {
            value,
            unmatched: found.unmatched,
            failures: found.failures,
        })
    }

    // Only a Soulseek folder lists the files a grab lands, so only a folder is
    // judged by its names.
    async fn free_to_land(
        &self,
        sub: &AlbumSub,
        candidates: Vec<ReleaseView>,
    ) -> Result<Vec<ReleaseView>, ImportError> {
        if candidates
            .iter()
            .all(|candidate| candidate.audio_extensions.is_none())
        {
            return Ok(candidates);
        }
        let missing = self
            .collaborators
            .storage()
            .tracks()
            .wanted_without_file(sub.album.id)
            .await?;
        self.folders_free_to_land(sub, &missing, candidates).await
    }

    // A folder whose files for every missing track would land on names other
    // files hold imports nothing, so no grab of it starts.
    async fn folders_free_to_land(
        &self,
        sub: &AlbumSub,
        missing: &[Track],
        candidates: Vec<ReleaseView>,
    ) -> Result<Vec<ReleaseView>, ImportError> {
        if missing.is_empty() {
            return Ok(candidates);
        }
        let mut names = NameHolders::read(
            self.collaborators.storage(),
            &sub.album,
            &sub.artist,
            NameRule::Album,
        )
        .await?;
        let mut kept = Vec::with_capacity(candidates.len());
        let mut a_folder_lands = false;
        for candidate in candidates {
            let lands = match &candidate.audio_extensions {
                Some(extensions) => {
                    let free = names.any_free(missing, extensions).await?;
                    a_folder_lands |= free;
                    free
                }
                None => true,
            };
            if lands {
                kept.push(candidate);
            }
        }
        let holder = if a_folder_lands {
            None
        } else {
            names.any_holder()
        };
        self.collaborators
            .held_names()
            .note_album(&sub.album, holder);
        Ok(kept)
    }
}

struct AlbumSub {
    artist: Artist,
    album: Album,
    profile: QualityProfile,
    track_ids: Vec<i64>,
    judged: JudgedReleases,
    searched: SearchedItem,
}

#[async_trait]
impl MediaAcquisition for MusicAcquisition<'_> {
    type Scope = Artist;
    type SubScope = AlbumSub;

    fn loop_kind(&self) -> &'static str {
        "music"
    }

    fn tick_cap(&self) -> Option<NonZeroUsize> {
        None
    }

    async fn asks_a_source(&self) -> Result<bool, ImportError> {
        Ok(
            !query::search_sources(self.collaborators.storage(), &SearchCategories::MUSIC)
                .await?
                .is_empty(),
        )
    }

    fn storage(&self) -> &Storage {
        self.collaborators.storage()
    }

    async fn scopes(&self, _now: Timestamp) -> Result<Vec<Artist>, ImportError> {
        Ok(self
            .collaborators
            .storage()
            .artists()
            .list_monitored()
            .await?)
    }

    fn last_search_at(&self, scope: &Artist) -> Option<Timestamp> {
        scope.last_search_at
    }

    async fn owes_retry(&self, scope: &Artist, now: Timestamp) -> Result<bool, ImportError> {
        self.collaborators
            .storage()
            .grab_history()
            .retries_owed(RetryScope::Artist(scope.id), now)
            .await
            .map(|owed| !owed.is_empty())
            .map_err(ImportError::from)
    }

    async fn mark_searched(
        &self,
        scope: &Artist,
        turn: SearchTurn,
        now: Timestamp,
    ) -> Result<(), ImportError> {
        match turn {
            SearchTurn::Scheduled => self
                .collaborators
                .storage()
                .artists()
                .mark_searched(scope.id, now)
                .await
                .map_err(ImportError::from),
            // A stamp here would hold back the albums this visit did not search.
            SearchTurn::OutOfTurn => Ok(()),
        }
    }

    fn searched_items(&self, sub: &AlbumSub, _now: Timestamp) -> Vec<SearchedItem> {
        vec![sub.searched]
    }

    async fn mark_sub_searched(&self, sub: &AlbumSub, now: Timestamp) -> Result<(), ImportError> {
        let cycle = self
            .empty_searches
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&sub.album.id);
        let albums = self.collaborators.storage().albums();
        albums.mark_searched(sub.album.id, now).await?;
        // The engine reads an error here as a failed stamp, so a failed count is
        // logged as what it is.
        if let Some(cycle) = cycle
            && let Err(err) = albums.note_search_cycle(sub.album.id, cycle).await
        {
            tracing::warn!(album_id = sub.album.id, error = %err, "music acquisition could not count the album's empty search");
        }
        Ok(())
    }

    async fn plan(&self, scope: &Artist, now: Timestamp) -> Result<Vec<AlbumSub>, ImportError> {
        // Load the artist's quality profile once, then one sub-scope per monitored
        // album — Lidarr's per-album model. The album's track ids are the covered
        // children the engine reserves; loading them here keeps `covered` a sync,
        // storage-free projection.
        let storage = self.collaborators.storage();
        let profile = reference::quality_profile(storage, scope.quality_profile_id).await?;
        let albums = storage.albums().by_artist(scope.id).await?;
        let stamps = storage.albums().last_searched(scope.id).await?;
        let owed = storage
            .grab_history()
            .retries_owed(RetryScope::Artist(scope.id), now)
            .await?;
        let mut subs = Vec::new();
        for album in albums
            .into_iter()
            .filter(|album| album.monitored && self.albums.includes(album.id))
        {
            let track_ids = storage
                .tracks()
                .by_album(album.id)
                .await?
                .into_iter()
                .map(|track| track.id)
                .collect();
            let judged = storage
                .grab_history()
                .judged_releases(album.id, MatcherVersion::new(cider_import::MATCHER_VERSION))
                .await?;
            subs.push(AlbumSub {
                artist: scope.clone(),
                searched: SearchedItem {
                    last_search_at: stamps.get(&album.id).copied(),
                    sought: Sought::Missing {
                        since: album.missing_since(scope.added_at),
                    },
                    owes_retry: owed.contains(&album.id),
                },
                album,
                profile: profile.clone(),
                track_ids,
                judged: JudgedReleases::new(judged),
            });
        }
        Ok(subs)
    }

    fn covered(&self, sub: &AlbumSub) -> Vec<i64> {
        sub.track_ids.clone()
    }

    fn target_label(&self, sub: &AlbumSub) -> String {
        format!(
            "{} - {} (album #{})",
            sub.artist.name, sub.album.title, sub.album.id
        )
    }

    fn match_policy(&self, _sub: &AlbumSub) -> MatchPolicy {
        // `search` already kept only the album's own releases (name, then file
        // list): the engine takes the top-ranked survivor.
        MatchPolicy::TrustTargetedQuery
    }

    fn matches(&self, _sub: &AlbumSub, _candidate: Candidate<'_>) -> bool {
        // Never consulted under `TrustTargetedQuery`.
        true
    }

    fn already_judged(&self, sub: &AlbumSub, release: &ReleaseView) -> bool {
        sub.judged.contains(release)
    }

    async fn accepts_any(&self, kind: ReleaseUrlKind) -> Result<bool, ImportError> {
        self.clients
            .accepts_any(kind)
            .await
            .map_err(acquire::map_search_error)
    }

    async fn is_wanted(&self, sub: &AlbumSub, now: Timestamp) -> Result<bool, ImportError> {
        album_is_wanted(self.collaborators.storage(), sub.album.id, now)
            .await
            .map_err(ImportError::from)
    }

    async fn failure_history(&self, sub: &AlbumSub) -> Result<ConsecutiveFailures, ImportError> {
        self.collaborators
            .storage()
            .track_history()
            .album_failures(sub.album.id)
            .await
            .map_err(ImportError::from)
    }

    async fn search(
        &self,
        sub: &AlbumSub,
        deadline: Option<std::time::Duration>,
        now: Timestamp,
    ) -> Result<Diagnosed<PlanOutcome>, ImportError> {
        let mut found = self
            .collaborators
            .album_candidates(
                &sub.artist,
                &sub.album,
                &album_query(&sub.artist.name, &sub.album.title),
                &sub.profile,
                CandidatesFor::Grab {
                    judged: &sub.judged,
                    deadline,
                },
                now,
            )
            .await?;
        // A leg that failed is a failed search, never an empty one.
        match found.failed_leg.take() {
            Some(leg) => Err(acquire::map_search_error(leg.into_error())),
            None => self.landable(sub, found).await,
        }
    }

    async fn record_grab(
        &self,
        sub: &AlbumSub,
        release: &ReleaseView,
        now: Timestamp,
    ) -> Result<(), ImportError> {
        let storage = self.collaborators.storage().clone();
        let events = self.collaborators.events().clone();
        let adapter_cache = self.collaborators.adapter_cache.clone();
        let clients = Arc::clone(&self.clients);
        let album = sub.album.clone();
        let release = release.clone();
        // The grab outlives this call, so it searches through the clones it owns.
        acquire::run_detached(async move {
            grab_for_album(
                &SearchService::new(&storage, adapter_cache),
                &storage,
                &events,
                clients.as_ref(),
                &album,
                &release,
                now,
            )
            .await
        })
        .await
    }

    async fn record_grab_failure(
        &self,
        sub: &AlbumSub,
        release: &ReleaseView,
        now: Timestamp,
    ) -> Result<(), ImportError> {
        // One `Failed` row on every track at a single `now`, as the reconciler
        // writes: one failure batch the backoff counts.
        self.collaborators
            .storage()
            .track_history()
            .record_album(
                sub.album.id,
                AlbumTracks::All,
                &AlbumEntry {
                    release_title: &release.title,
                    grab: EntryGrab::Unlinked,
                    created_at: now,
                },
            )
            .await
            .map(|_written| ())
            .map_err(ImportError::from)
    }

    async fn record_copy_refusal(
        &self,
        sub: &AlbumSub,
        release: &ReleaseView,
        reason: &str,
        now: Timestamp,
    ) -> Result<(), ImportError> {
        acquire::shared::refuse_copy(
            self.collaborators.storage(),
            GrabTarget {
                kind: GrabTargetKind::Album,
                id: sub.album.id,
            },
            release,
            reason,
            now,
        )
        .await
    }

    async fn record_search_outcome(
        &self,
        sub: &AlbumSub,
        end: &SearchEnd,
        at: Timestamp,
    ) -> Result<(), ImportError> {
        {
            let mut empty = self
                .empty_searches
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            match end.cycle() {
                Some(cycle) => empty.insert(sub.album.id, cycle),
                None => empty.remove(&sub.album.id),
            };
        }
        self.collaborators
            .storage()
            .activity_events()
            .record_search_outcome(ActivitySubject::Album(sub.album.id), end, at)
            .await
            .map(|_written| ())
            .map_err(ImportError::from)
    }
}

/// Run the music search/grab loop forever, a cycle at once whenever `wake` is
/// notified. Each cycle re-reads its cadence and
/// per-artist re-search floor from the `webhooks_settings` row (`rss_sync_secs` /
/// `rss_min_recheck_secs`), so a change applies without a
/// restart; spawned only when a music-metadata provider is configured.
pub async fn run_music_search_loop(collaborators: Arc<MusicCollaborators>, wake: Arc<Notify>) {
    let collaborators = &collaborators;
    crate::reload::every_or_woken(
        || crate::reload::webhooks(collaborators.storage()),
        |settings: &WebhooksSettings| settings.rss_sync_secs.duration(),
        &wake,
        (),
        move |settings: WebhooksSettings, ()| async move {
            let min_recheck = crate::reload::window(settings.rss_min_recheck_secs);
            let clients: Arc<dyn ClientRouter> = Arc::new(StoredClients::new(
                collaborators.storage().clone(),
                collaborators.adapter_cache.clone(),
            ));
            let _metrics =
                music_search_once(collaborators, &clients, min_recheck, Timestamp::now).await;
        },
    )
    .await;
}

// Only the name rule refusing every torrent proves none is the album; a file
// list that could not be read proves nothing, so named torrents the file-list
// check dropped are unconfirmed.
fn album_search_outcome(
    kept: Vec<ReleaseView>,
    torrents_found: usize,
    named: usize,
    refused: usize,
    sample_titles: Vec<String>,
) -> PlanOutcome {
    if !kept.is_empty() || (torrents_found == 0 && refused == 0) {
        PlanOutcome::Releases(kept)
    } else if torrents_found == 0 {
        PlanOutcome::NoneAcceptable {
            candidates: refused,
        }
    } else if named == 0 {
        PlanOutcome::Refused {
            candidates: torrents_found,
            sample_titles,
        }
    } else {
        PlanOutcome::Unconfirmed {
            candidates: torrents_found,
        }
    }
}

// A binary crate has no `lib` target, so out-of-crate integration tests cannot reach it.
// The item pass runs after every album search of the tick, through the same
// adapter cache, so the album and item searches share one Soulseek budget.
async fn music_search_once<C>(
    collaborators: &Arc<MusicCollaborators>,
    clients: &Arc<dyn ClientRouter>,
    min_recheck: SignedDuration,
    clock: C,
) -> TickMetrics
where
    C: Fn() -> Timestamp + Send + Sync,
{
    let albums = MusicAcquisition::new(collaborators, clients);
    let albums = engine::run_loop(&albums, min_recheck, &clock).await;
    let items = TrackFillAcquisition::new(collaborators, clients);
    albums + engine::run_loop(&items, min_recheck, &clock).await
}

// The album's grab row is its no-double-grab gate; a release the artist-pack
// fallback chose downloads only the album's files.
async fn grab_for_album(
    search: &SearchService<'_>,
    storage: &Storage,
    events: &EventBus,
    clients: &dyn ClientRouter,
    album: &Album,
    release: &ReleaseView,
    now: Timestamp,
) -> Result<(), ImportError> {
    let target = PushTarget::Title {
        link: GrabTarget {
            kind: GrabTargetKind::Album,
            id: album.id,
        },
        pack: release
            .pack_files
            .clone()
            .map_or(FileSelection::Whole, FileSelection::Only),
    };
    super::push_music_release(search, clients, release, target, now).await?;
    super::record_and_announce_album_grab(storage, events, album, &release.title, now).await;
    Ok(())
}

// The album row is read here rather than taken from the caller's plan, which loads an artist's albums once before searching any of them.
async fn album_is_wanted(
    storage: &Storage,
    album_id: i64,
    now: Timestamp,
) -> Result<bool, cider_storage::StorageError> {
    let Some(album) = storage.albums().by_id(album_id).await? else {
        return Ok(false);
    };
    // Unmonitored and future-dated albums short-circuit before any track I/O.
    // `album_state` re-checks the release date as part of its pure decision, but
    // only after facts we can skip loading here.
    if !album.is_out(now) {
        return Ok(false);
    }
    let files = storage.tracks().album_file_counts(album.id).await?;
    let is_downloading = storage
        .grab_history()
        .has_open_grab(GrabTargetKind::Album, album.id)
        .await?;
    Ok(cider_core::album_state(
        album.released_at,
        now,
        files.has_wanted_tracks(),
        files.all_wanted_filed(),
        is_downloading,
    ) == cider_core::LibraryState::Missing)
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use std::collections::BTreeSet;
    use std::path::PathBuf;
    use std::sync::Arc;

    use async_trait::async_trait;
    use jiff::{SignedDuration, Timestamp};
    use tempfile::TempDir;
    use wiremock::MockServer;

    use cider_core::{
        GrabStatus, GrabTargetKind, IndexerAuth, MediaType, QualityProfile, QualityTier,
        ReleaseType, TrackHistoryKind, TrackerKind,
    };
    use cider_download::{
        ClientEndpoint, DownloadClient, DownloadClientAuthKind, DownloadClientId,
        DownloadClientKind, DownloadError, DownloadHandle, EnqueueRequest, FileSelection,
        FinishedOutput, NetworkSession, QueueItem, ReleaseUrl, WantedFiles,
    };
    use cider_events::{BusConfig, EventBus};
    use cider_storage::test_util::{self, Placement, TestStorage, at, storage};
    use cider_storage::{
        ActivitySubject, ArtistUpdate, BlocklistKind, GrabTarget, MatcherVersion, NewAlbum,
        NewArtist, NewDownloadClient, NewGrab, NewIndexer, NewTrack, NewTrackHistory, Storage,
        TargetSearchOutcome,
    };
    use cider_test_support::FakeDownloadClient;

    mod album_held;
    mod item;
    mod item_sources;
    mod wanted_gate;

    use cider_import::ImportError;
    use cider_search::{ClientRouter, RoutedClient, SearchServiceError};

    use crate::acquire::import_loop::ImportLeg as _;
    use crate::acquire::shared::test::{
        ALWAYS_BLOCKED_CLIENT_URL, SOULSEEK_URL, recorded_clients, seed_client,
    };
    use crate::acquire::{ClientList, StoredClients};
    use crate::reconcile::dead_post::DeadPosts;

    fn qbit_router<D>(client: &D) -> Arc<dyn ClientRouter>
    where
        D: DownloadClient + Clone + 'static,
    {
        Arc::new(ClientList::qbittorrent(1, client.clone()))
    }

    fn one_client<D>(kind: DownloadClientKind, client: &D) -> Arc<dyn ClientRouter>
    where
        D: DownloadClient + Clone + 'static,
    {
        Arc::new(ClientList::one(1, kind, client.clone()))
    }

    fn no_clients() -> Arc<dyn ClientRouter> {
        Arc::new(ClientList(Vec::new()))
    }

    fn stored_clients(storage: &Storage) -> Arc<dyn ClientRouter> {
        Arc::new(StoredClients::new(storage.clone(), dialling_cache()))
    }

    #[tokio::test]
    async fn capability_router_picks_the_accepting_client_lowest_id_first() {
        let magnet = ReleaseUrl::Magnet("magnet:?xt=urn:btih:x".to_owned());
        let folder = ReleaseUrl::PeerFolder {
            peer: "p".to_owned(),
            remote_dir: "Album".to_owned(),
        };
        let only_qbit_storage = storage().await;
        let TestStorage { storage, dir: _dir } = storage().await;
        seed_client(
            &storage,
            DownloadClientKind::Qbittorrent,
            "http://127.0.0.1:8080",
        )
        .await;
        seed_client(&storage, DownloadClientKind::Soulseek, SOULSEEK_URL).await;
        seed_client(
            &storage,
            DownloadClientKind::Qbittorrent,
            "http://127.0.0.1:8081",
        )
        .await;
        seed_client(
            &only_qbit_storage.storage,
            DownloadClientKind::Qbittorrent,
            "http://127.0.0.1:8080",
        )
        .await;

        let routed = |outcome: Result<RoutedClient, _>| outcome.map(|chosen| chosen.id);
        let mixed = stored_clients(&storage);
        let seen = (
            routed(mixed.route(&magnet).await).map_err(|err| err.to_string()),
            routed(mixed.route(&folder).await).map_err(|err| err.to_string()),
            matches!(
                stored_clients(&only_qbit_storage.storage)
                    .route(&folder)
                    .await,
                Err(SearchServiceError::NoCapableClient(_))
            ),
        );

        assert_eq!(
            (Ok(1), Ok(2), true),
            seen,
            "a magnet goes to the lowest-id qBittorrent, a peer folder to Soulseek, and a peer \
             folder with no Soulseek client nowhere",
        );
        storage.close().await;
        only_qbit_storage.storage.close().await;
    }

    use cider_test_support::file_grab_link::{FileTable, file_grab_links};
    use cider_test_support::mocks::{
        EMPTY_FEED, FeedItem, feed, mount_search, torznab_item, tv_newznab_mock,
    };

    use super::{MusicCollaborators, album_is_wanted, music_search_once};
    use crate::acquire::strategy::{PlanOutcome, TickMetrics};
    use crate::acquire::test_support::{dialling_cache, no_throttle};

    use crate::music::test::{ALBUM_RG, ARTIST_MBID, collaborators_with};

    // A FLAC release title that parses inside the seeded music profile.
    const RELEASE_TITLE: &str = "Pink Floyd - Animals (1977) [FLAC]";
    const RELEASE_MAGNET: &str = "magnet:?xt=urn:btih:animalsdeadbeefcafef00dba5eba11feedfaced0";

    fn music_profile() -> QualityProfile {
        // Mirrors the seeded "High Quality" music profile (migration 0035): the
        // scorer classifies an audio release from its codec, so a real FLAC
        // release lands on `QualityTier::Flac` and survives `search_targeted_diagnosed`'s
        // disqualification filter without the profile having to allow `Unknown`.
        QualityProfile {
            upgrade_allowed: false,
            ..test_util::quality_profile(
                "Music HQ",
                MediaType::Music,
                &[
                    QualityTier::Flac,
                    QualityTier::Mp3_320,
                    QualityTier::Vorbis_High,
                ],
                QualityTier::Flac,
            )
        }
    }

    async fn seed_artist_album_tracks(storage: &Storage, track_count: u16) -> (i64, i64, Vec<i64>) {
        seed_artist_album_tracks_released(storage, track_count, Some(at(100))).await
    }

    async fn seed_artist_album_tracks_released(
        storage: &Storage,
        track_count: u16,
        released_at: Option<Timestamp>,
    ) -> (i64, i64, Vec<i64>) {
        let titles: Vec<String> = (1..=track_count)
            .map(|number| format!("Track {number}"))
            .collect();
        seed_album_with_titles(storage, "Pink Floyd", "Animals", &titles, released_at).await
    }

    async fn seed_album_with_titles(
        storage: &Storage,
        artist: &str,
        album: &str,
        track_titles: &[String],
        released_at: Option<Timestamp>,
    ) -> (i64, i64, Vec<i64>) {
        seed_album_under(storage, "/music", artist, album, track_titles, released_at).await
    }

    async fn seed_album_under(
        storage: &Storage,
        root: &str,
        artist: &str,
        album: &str,
        track_titles: &[String],
        released_at: Option<Timestamp>,
    ) -> (i64, i64, Vec<i64>) {
        let placement = Placement::seed(storage, root, music_profile()).await;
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
                mb_id: Some(cider_core::MbId::try_from(ARTIST_MBID).expect("mbid")),
                added_at: at(2),
                ..test_util::new_artist(artist, placement, metadata)
            })
            .await
            .expect("artist");
        let album = storage
            .albums()
            .create(&NewAlbum {
                artist_id: artist.id,
                mb_id: Some(cider_core::MbId::try_from(ALBUM_RG).expect("rg mbid")),
                title: album.to_owned(),
                release_type: ReleaseType::Album,
                released_at,
                monitored: true,
            })
            .await
            .expect("album");
        let mut track_ids = Vec::new();
        for (number, title) in (1..).zip(track_titles) {
            let track = storage
                .tracks()
                .create(&NewTrack {
                    album_id: album.id,
                    mb_id: None,
                    disc_number: 1,
                    track_number: number,
                    title: title.clone(),
                    duration_ms: Some(200_000),
                })
                .await
                .expect("track");
            track_ids.push(track.id);
        }
        (artist.id, album.id, track_ids)
    }

    async fn seed_download_client(storage: &Storage) {
        storage
            .download_clients()
            .create(&test_util::new_download_client(
                "qbit",
                DownloadClientKind::Qbittorrent,
                "http://127.0.0.1:8080",
            ))
            .await
            .expect("download client");
    }

    async fn seed_indexer(storage: &Storage, name: &str, server: &MockServer) {
        storage
            .indexers()
            .create(&test_util::new_indexer(
                name,
                TrackerKind::Torznab,
                &format!("{}/api", server.uri()),
                &[3040],
            ))
            .await
            .expect("indexer");
    }

    fn quiet_collaborators(storage: &Storage) -> Arc<MusicCollaborators> {
        let (bus, _disp) = EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");
        Arc::new(collaborators_with(
            storage,
            cider_test_support::FakeMusicMetadataProvider::new(),
            Arc::new(bus),
            dialling_cache(),
        ))
    }

    async fn grabbed_track_rows(storage: &Storage, track_id: i64) -> usize {
        storage
            .track_history()
            .by_track(track_id)
            .await
            .expect("history")
            .iter()
            .filter(|row| row.kind == TrackHistoryKind::Grabbed)
            .count()
    }

    async fn failed_track_rows(storage: &Storage, track_id: i64) -> usize {
        storage
            .track_history()
            .by_track(track_id)
            .await
            .expect("history")
            .iter()
            .filter(|row| row.kind == TrackHistoryKind::Failed)
            .count()
    }

    async fn blocklisted_titles(storage: &Storage) -> Vec<Option<String>> {
        storage
            .blocklist()
            .list()
            .await
            .expect("the blocklist reads")
            .into_iter()
            .map(|entry| entry.title)
            .collect()
    }

    // An album missing for 30 days or more is searched once a day: the loop
    // stamps the album it searched, and five hours on leaves it while its
    // artist is due again.
    #[tokio::test]
    async fn an_album_missing_for_over_thirty_days_is_searched_once_a_day() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (_artist, album, _tracks) = seed_artist_album_tracks(&storage, 2).await;
        seed_download_client(&storage).await;
        let indexer =
            tv_newznab_mock("Another Band - Another Record 2001 FLAC", RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let collaborators = quiet_collaborators(&storage);
        let client = FakeDownloadClient::new();
        let clients = qbit_router(&client);
        let day = 86_400;
        let four_hours = SignedDuration::from_hours(4);

        let first = music_search_once(&collaborators, &clients, four_hours, || at(40 * day)).await;
        let second = music_search_once(&collaborators, &clients, four_hours, || {
            at(40 * day + 5 * 3_600)
        })
        .await;

        assert_eq!(
            ((1, 0), Some(at(40 * day))),
            (
                (first.considered, second.considered),
                storage
                    .albums()
                    .last_search_at(album)
                    .await
                    .expect("the album's stamp"),
            ),
            "the album is searched and stamped on day 40, then not again five hours on",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_copy_whose_grab_is_refused_twice_is_blocklisted() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let _seeded = seed_artist_album_tracks(&storage, 2).await;
        seed_download_client(&storage).await;
        let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let collaborators = quiet_collaborators(&storage);
        let routed = qbit_router(&RefusesEveryGrab::new(peer_folder_drifted));

        let first = music_search_once(&collaborators, &routed, no_throttle(), || at(10_000)).await;
        let after_first = blocklisted_titles(&storage).await;
        // Five hours on, past the 4 h backoff any failed grab may start.
        let second = music_search_once(&collaborators, &routed, no_throttle(), || at(28_000)).await;

        assert_eq!(
            (
                (1, 1),
                Vec::<Option<String>>::new(),
                (1, 1),
                vec![Some(RELEASE_TITLE.to_owned())],
            ),
            (
                (first.considered, first.errored),
                after_first,
                (second.considered, second.errored),
                blocklisted_titles(&storage).await,
            ),
            "the first refusal blocklists nothing; the second blocklists the copy",
        );
        storage.close().await;
    }

    const REFUSED_COPIES: [(&str, &str, u32); 3] = [
        (
            "Pink Floyd - Animals (1977) [FLAC]",
            "magnet:?xt=urn:btih:a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1",
            90,
        ),
        (
            "Pink Floyd - Animals (1977) [FLAC] [CD]",
            "magnet:?xt=urn:btih:b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2",
            80,
        ),
        (
            "Pink Floyd - Animals (1977) [FLAC] [Vinyl]",
            "magnet:?xt=urn:btih:c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3",
            70,
        ),
    ];

    async fn three_copies_indexer() -> MockServer {
        use wiremock::matchers::{method, query_param};
        use wiremock::{Mock, ResponseTemplate};

        let items: Vec<FeedItem<'_>> = REFUSED_COPIES
            .iter()
            .map(|&(title, magnet, seeders)| FeedItem {
                length: 300_000_000,
                seeders: Some(seeders),
                ..torznab_item(title, magnet, 3040)
            })
            .collect();
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(query_param("t", "search"))
            .respond_with(ResponseTemplate::new(200).set_body_string(feed(&items)))
            .mount(&server)
            .await;
        server
    }

    #[tokio::test]
    async fn an_album_refused_six_times_by_soulseek_peers_is_not_damped() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (_artist_id, _album_id, track_ids) = seed_artist_album_tracks(&storage, 2).await;
        seed_download_client(&storage).await;
        let indexer = three_copies_indexer().await;
        seed_indexer(&storage, "primary", &indexer).await;
        let collaborators = quiet_collaborators(&storage);
        let routed = qbit_router(&RefusesEveryGrab::new(peer_silent));

        let mut ticks = Vec::new();
        for minute in 0..6 {
            let tick = music_search_once(&collaborators, &routed, no_throttle(), || {
                at(10_000 + 60 * minute)
            })
            .await;
            ticks.push((tick.considered, tick.errored));
        }
        let mut failure_rows = 0;
        for track_id in &track_ids {
            failure_rows += failed_track_rows(&storage, *track_id).await;
        }
        let mut blocklisted = blocklisted_titles(&storage).await;
        blocklisted.sort();

        assert_eq!(
            (
                vec![(1, 1); 6],
                0,
                REFUSED_COPIES
                    .map(|(title, _magnet, _seeders)| Some(title.to_owned()))
                    .to_vec(),
            ),
            (ticks, failure_rows, blocklisted),
            "every tick searches the album, no failure row damps it, and each copy is \
             blocklisted after its second refusal",
        );
        storage.close().await;
    }

    // A wanted album whose grab fails (here a qBittorrent client that
    // answers nothing it is asked) records a `Failed` track-history row per
    // track, and the backoff then damps the album so a later tick does not
    // re-grab it.
    #[tokio::test]
    async fn a_failed_grab_records_a_failure_row_and_backs_off_the_album() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (_artist_id, _album_id, track_ids) = seed_artist_album_tracks(&storage, 2).await;
        let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let silent_client = MockServer::start().await;
        crate::acquire::shared::test::seed_client(
            &storage,
            DownloadClientKind::Qbittorrent,
            &silent_client.uri(),
        )
        .await;
        let clients = stored_clients(&storage);
        let collaborators = quiet_collaborators(&storage);

        // Tick one: the album is considered, the grab fails at the client, and a
        // `Failed` row lands on every track.
        let first = music_search_once(&collaborators, &clients, no_throttle(), || at(10_000)).await;
        assert_eq!(1, first.considered, "the wanted album is considered");
        assert_eq!(0, first.grabbed, "nothing grabbed through a failing client");
        assert_eq!(1, first.errored, "the failed grab errors");
        for track_id in &track_ids {
            assert_eq!(
                1,
                failed_track_rows(&storage, *track_id).await,
                "every track carries one Failed row for the failed grab",
            );
        }

        // Tick two, a minute later: the recorded failure damps the album, so it
        // is skipped — not considered, not re-grabbed, and no second batch of
        // Failed rows (the hot-loop is closed).
        let second =
            music_search_once(&collaborators, &clients, no_throttle(), || at(10_060)).await;
        assert_eq!(0, second.considered, "the damped album is skipped");
        assert_eq!(0, second.errored, "no re-grab, no new error");
        for track_id in &track_ids {
            assert_eq!(
                1,
                failed_track_rows(&storage, *track_id).await,
                "still exactly one Failed row — no re-grab wrote a second",
            );
        }
        storage.close().await;
    }

    async fn record_failure_batch(storage: &Storage, track_ids: &[i64], at: Timestamp) {
        for track_id in track_ids {
            storage
                .track_history()
                .insert(&NewTrackHistory {
                    track_id: *track_id,
                    kind: TrackHistoryKind::Failed,
                    release_title: Some(RELEASE_TITLE.to_owned()),
                    created_at: at,
                })
                .await
                .expect("the failure row lands");
        }
    }

    // How many releases one tick a week after the album's `failures`-th
    // failure enqueues — far past the longest backoff.
    async fn enqueued_after_failures(failures: i64) -> usize {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (_artist_id, _album_id, track_ids) = seed_artist_album_tracks(&storage, 2).await;
        seed_download_client(&storage).await;
        let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        for batch in 1..=failures {
            record_failure_batch(&storage, &track_ids, at(batch * 1_000)).await;
        }
        let collaborators = quiet_collaborators(&storage);
        let client = FakeDownloadClient::new();

        let _metrics =
            music_search_once(&collaborators, &qbit_router(&client), no_throttle(), || {
                at(failures * 1_000 + 7 * 86_400)
            })
            .await;

        storage.close().await;
        client.enqueued_count()
    }

    #[tokio::test]
    async fn an_album_with_six_failed_grabs_keeps_searching_once_its_backoff_passes() {
        assert_eq!(
            (1, 1),
            (
                enqueued_after_failures(5).await,
                enqueued_after_failures(6).await
            ),
            "five failures and six alike search again once the backoff passed",
        );
    }

    #[tokio::test]
    async fn an_album_whose_download_brought_nothing_new_searches_again_once_its_backoff_passes() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (_artist_id, album_id, track_ids) = seed_artist_album_tracks(&storage, 2).await;
        seed_download_client(&storage).await;
        let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        storage
            .grab_history()
            .insert(&NewGrab {
                external_id: Some("hash-refused-copy".to_owned()),
                media_target: Some(GrabTarget {
                    kind: GrabTargetKind::Album,
                    id: album_id,
                }),
                status: GrabStatus::Failed,
                ..test_util::new_grab(
                    "rid-refused-copy",
                    "Pink Floyd - Animals (Instrumentals) [FLAC]",
                    1_000,
                )
            })
            .await
            .expect("the refused grab is recorded");
        storage
            .grab_history()
            .stamp_matcher_version(
                1,
                "hash-refused-copy",
                album_id,
                MatcherVersion::new(cider_import::MATCHER_VERSION),
            )
            .await
            .expect("the matcher's verdict is stamped");
        record_failure_batch(&storage, &track_ids, at(2_000)).await;
        let collaborators = quiet_collaborators(&storage);
        let client = FakeDownloadClient::new();

        // A day on, past the 4 h backoff the one failure started.
        let metrics =
            music_search_once(&collaborators, &qbit_router(&client), no_throttle(), || {
                at(2_000 + 86_400)
            })
            .await;

        assert_eq!(
            (1, 1),
            (metrics.considered, client.enqueued_count()),
            "the album searches again on its own, and another copy is grabbed",
        );
        storage.close().await;
    }

    // A download client cider cannot reach fails every grab before it is sent.
    // That backs the album off, but the copy is not at fault, so the search
    // never stops: a tick past each of six backoff windows searches the album,
    // a tick inside a window does not, and the next one past it searches again.
    #[tokio::test]
    async fn a_client_unreachable_across_six_backoff_windows_stops_no_album() {
        const WINDOW: i64 = 49 * 3_600;
        let TestStorage { storage, dir: _dir } = storage().await;
        let _seeded = seed_artist_album_tracks(&storage, 2).await;
        let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        crate::acquire::shared::test::seed_client(
            &storage,
            DownloadClientKind::Qbittorrent,
            "http://127.0.0.1:1",
        )
        .await;
        let clients = stored_clients(&storage);
        let collaborators = quiet_collaborators(&storage);

        let mut ticks = Vec::new();
        for window in 0..6 {
            let tick = music_search_once(&collaborators, &clients, no_throttle(), || {
                at(10_000 + window * WINDOW)
            })
            .await;
            ticks.push((tick.considered, tick.errored));
        }
        for later in [5 * WINDOW + 60, 6 * WINDOW] {
            let tick = music_search_once(&collaborators, &clients, no_throttle(), || {
                at(10_000 + later)
            })
            .await;
            ticks.push((tick.considered, tick.errored));
        }

        assert_eq!(
            [vec![(1, 1); 6], vec![(0, 0), (1, 1)]].concat(),
            ticks,
            "an unreachable client backs the album off and never stops its search",
        );
        storage.close().await;
    }

    async fn album_under(storage: &Storage, artist_id: i64, title: &str) -> (i64, Vec<i64>) {
        let album = storage
            .albums()
            .create(&NewAlbum {
                artist_id,
                mb_id: None,
                title: title.to_owned(),
                release_type: ReleaseType::Album,
                released_at: Some(at(100)),
                monitored: true,
            })
            .await
            .expect("album")
            .id;
        let mut track_ids = Vec::new();
        for number in 1..=2 {
            let track = storage
                .tracks()
                .create(&NewTrack {
                    album_id: album,
                    mb_id: None,
                    disc_number: 1,
                    track_number: number,
                    title: format!("{title} {number}"),
                    duration_ms: Some(200_000),
                })
                .await
                .expect("track");
            track_ids.push(track.id);
        }
        (album, track_ids)
    }

    // Search-missing bypasses the backoff, however many failures it counts: it
    // searches the album that failed six times beside the one that failed once.
    #[tokio::test]
    async fn search_missing_searches_an_album_whatever_its_failures() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (artist_id, _searched, searched_tracks) = seed_artist_album_tracks(&storage, 2).await;
        let (_failing, failing_tracks) = album_under(&storage, artist_id, "Meddle").await;
        seed_download_client(&storage).await;
        let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        for batch in 1..=6 {
            record_failure_batch(&storage, &failing_tracks, at(batch * 1_000)).await;
        }
        record_failure_batch(&storage, &searched_tracks, at(6_000)).await;
        let collaborators = quiet_collaborators(&storage);
        let client = FakeDownloadClient::new();
        let artist = storage
            .artists()
            .by_id(artist_id)
            .await
            .expect("by_id")
            .expect("artist");

        let summary = super::search_artist_missing_now(
            collaborators.as_ref(),
            &qbit_router(&client),
            &artist,
            at(6_060),
        )
        .await;

        assert_eq!(
            (2, 1, 1),
            (summary.considered, summary.grabbed, client.enqueued_count()),
            "both albums are searched; the one the indexer's release names is grabbed",
        );
        storage.close().await;
    }

    // Acceptance: a tick with a fake indexer returning a release matching a
    // monitored, file-less album → exactly one grab fires, the release is pushed
    // to the download client, and every track of the album gets a Grabbed
    // track-history row (the grab's per-track record; the album's open
    // grab_history row is the no-double-grab gate).
    #[tokio::test]
    async fn tick_grabs_a_wanted_album_and_records_the_grab_gate() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (_artist_id, _album_id, track_ids) = seed_artist_album_tracks(&storage, 2).await;
        seed_download_client(&storage).await;
        let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let collaborators = quiet_collaborators(&storage);
        let client = FakeDownloadClient::new();

        let routed = qbit_router(&client);
        let metrics =
            music_search_once(&collaborators, &routed, no_throttle(), || at(10_000)).await;

        assert_eq!(1, metrics.considered, "one wanted album considered");
        assert_eq!(1, metrics.grabbed, "exactly one grab fired");
        assert_eq!(0, metrics.errored, "no errors");
        assert_eq!(1, client.enqueued_count(), "exactly one enqueue");
        assert_eq!(Some(RELEASE_MAGNET.to_owned()), client.last_enqueued_url());
        assert_eq!(
            Some(RELEASE_TITLE.to_owned()),
            client.last_enqueued_title(),
            "the album grab carries the release title to the client",
        );
        for track_id in &track_ids {
            assert_eq!(
                1,
                grabbed_track_rows(&storage, *track_id).await,
                "every track of the album carries one Grabbed row",
            );
        }
        storage.close().await;
    }

    // The client took the release and its open grab row gates the album, so it
    // is a grab: a per-track record that could not be written gates nothing and
    // must not report the grab failed, nor back the album off.
    #[tokio::test]
    async fn a_grab_whose_per_track_records_fail_is_still_a_grab() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (_artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
        seed_download_client(&storage).await;
        let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let collaborators = quiet_collaborators(&storage);
        let client = FakeDownloadClient::new();
        cider_test_support::fault::fail_inserts(&storage, "track_history").await;

        let metrics =
            music_search_once(&collaborators, &qbit_router(&client), no_throttle(), || {
                at(10_000)
            })
            .await;
        let open = storage
            .grab_history()
            .has_open_grab(GrabTargetKind::Album, album_id)
            .await
            .expect("the open grab reads");

        assert_eq!(
            (1, 0, 1, true),
            (
                metrics.grabbed,
                metrics.errored,
                client.enqueued_count(),
                open
            ),
            "the enqueued, recorded grab counts as grabbed",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_album_download_completing_before_its_grab_is_recorded_still_lands_linked_to_it() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let lib = TempDir::new().expect("library dir");
        let titles = ["Track 1".to_owned(), "Track 2".to_owned()];
        seed_album_under(
            &storage,
            &lib.path().to_string_lossy(),
            "Pink Floyd",
            "Animals",
            &titles,
            Some(at(100)),
        )
        .await;
        seed_download_client(&storage).await;
        let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let dl = TempDir::new().expect("download dir");
        let release = dl.path().join(RELEASE_TITLE);
        for (number, title) in (1..).zip(&titles) {
            crate::music::test::write_flac(
                &release.join(format!("{number:02} {title}.flac")),
                number,
                title,
                ALBUM_RG,
            );
        }
        // The fake hands its first enqueue the handle `hash-1`; a music import
        // tick lands after the client took the release and before the grab
        // records it.
        let client = FakeDownloadClient::new();
        client.add_completed("hash-1", RELEASE_TITLE, release);
        let collaborators = quiet_collaborators(&storage);
        let (tick_collaborators, tick_client) = (Arc::clone(&collaborators), client.clone());
        client.after_enqueue(move || {
            let (collaborators, client) = (Arc::clone(&tick_collaborators), tick_client.clone());
            async move {
                import_tick(&collaborators, &client).await;
            }
        });

        let metrics =
            music_search_once(&collaborators, &qbit_router(&client), no_throttle(), || {
                at(10_000)
            })
            .await;
        assert_eq!(1, metrics.grabbed, "the tick grabs the release once");
        import_tick(&collaborators, &client).await;
        let grab = storage
            .grab_history()
            .by_external_id("hash-1")
            .await
            .expect("grab lookup")
            .expect("grab row");

        assert_eq!(
            (vec![Some(grab.id); 2], GrabStatus::Imported),
            (
                file_grab_links(&storage, FileTable::Track)
                    .await
                    .into_iter()
                    .map(|link| link.grab_id)
                    .collect(),
                grab.status,
            ),
        );
        storage.close().await;
    }

    async fn import_tick(collaborators: &Arc<MusicCollaborators>, client: &FakeDownloadClient) {
        collaborators
            .import_client(
                1,
                client,
                &mut crate::music::import::ZeroProgressTracker::default(),
            )
            .await
            .expect("import tick");
    }

    #[tokio::test]
    async fn a_release_the_running_matcher_judged_is_not_grabbed_again() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (_artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
        seed_download_client(&storage).await;
        let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let collaborators = quiet_collaborators(&storage);
        let client = FakeDownloadClient::new();
        let routed = qbit_router(&client);
        let repo = storage.grab_history();

        let first = music_search_once(&collaborators, &routed, no_throttle(), || at(10_000)).await;
        let grab = repo
            .list()
            .await
            .expect("grabs")
            .pop()
            .expect("the first tick's grab");
        let external_id = grab.external_id.clone().expect("handle");
        repo.mark_status(grab.id, GrabStatus::Imported, 1_000)
            .await
            .expect("imported");
        repo.stamp_matcher_version(
            grab.download_client,
            &external_id,
            album_id,
            MatcherVersion::new(cider_import::MATCHER_VERSION),
        )
        .await
        .expect("stamp");
        let judged = music_search_once(&collaborators, &routed, no_throttle(), || at(20_000)).await;
        repo.stamp_matcher_version(
            grab.download_client,
            &external_id,
            album_id,
            MatcherVersion::new(cider_import::MATCHER_VERSION - 1),
        )
        .await
        .expect("restamp");
        let older = music_search_once(&collaborators, &routed, no_throttle(), || at(30_000)).await;

        assert_eq!(
            (1, (1, 0, 1), 1, 2),
            (
                first.grabbed,
                (judged.considered, judged.grabbed, judged.rejected),
                older.grabbed,
                client.enqueued_count(),
            ),
            "the imported release is left ungrabbed while the running matcher's verdict \
             stands, and grabbed again once only an older matcher judged it",
        );
        storage.close().await;
    }

    // The judged release is passed over before the file-list check stops at
    // the first copy holding the album, so the next copy is checked and grabbed
    // rather than the search ending on the judged one.
    #[tokio::test]
    async fn a_judged_top_release_does_not_hide_the_next_copy() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (_artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
        seed_download_client(&storage).await;
        let fixture = serve_music_torrents(&[
            MusicTorrent {
                slug: "first",
                title: "Pink Floyd - Animals (1977) [FLAC]",
                seeders: 160,
                files: numbered_flacs(&["Track 1", "Track 2"]),
            },
            MusicTorrent {
                slug: "second",
                title: "Pink Floyd - Animals 1977 FLAC",
                seeders: 100,
                files: numbered_flacs(&["Track 1", "Track 2"]),
            },
        ])
        .await;
        seed_indexer(&storage, "primary", &fixture.indexer).await;
        let collaborators = quiet_collaborators(&storage);
        let client = FakeDownloadClient::new();
        let routed = qbit_router(&client);
        let repo = storage.grab_history();

        let _first = music_search_once(&collaborators, &routed, no_throttle(), || at(10_000)).await;
        let first = enqueued_slugs(&client, &fixture.tracker);
        let grab = repo
            .list()
            .await
            .expect("grabs")
            .pop()
            .expect("the first tick's grab");
        repo.mark_status(grab.id, GrabStatus::Imported, 1_000)
            .await
            .expect("imported");
        repo.stamp_matcher_version(
            grab.download_client,
            &grab.external_id.clone().expect("handle"),
            album_id,
            MatcherVersion::new(cider_import::MATCHER_VERSION),
        )
        .await
        .expect("stamp");
        let _second =
            music_search_once(&collaborators, &routed, no_throttle(), || at(20_000)).await;
        let second = enqueued_slugs(&client, &fixture.tracker);

        assert_eq!(
            (1, 2, true),
            (first.count, second.count, first.last != second.last),
            "the second tick grabs the copy the judged one ranked above: {first:?} then {second:?}",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_lifted_blocklist_entry_lets_its_album_grab_the_release_again() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (_artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
        seed_download_client(&storage).await;
        let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let collaborators = quiet_collaborators(&storage);
        let client = FakeDownloadClient::new();
        let routed = qbit_router(&client);

        let first = music_search_once(&collaborators, &routed, no_throttle(), || at(10_000)).await;
        let release_id = refuse_newest_grab_track_by_track(&storage, album_id).await;
        assert!(
            storage
                .blocklist()
                .remove(&release_id)
                .await
                .expect("the entry is lifted"),
            "the entry existed",
        );
        let second = music_search_once(&collaborators, &routed, no_throttle(), || at(20_000)).await;

        assert_eq!(
            (1, 1, 2, None),
            (
                first.grabbed,
                second.grabbed,
                client.enqueued_count(),
                storage
                    .activity_events()
                    .latest_search_outcome(&[ActivitySubject::Album(album_id)])
                    .await
                    .expect("the outcome reads back")
                    .map(|stored| stored.outcome)
                    .filter(|outcome| { matches!(outcome, TargetSearchOutcome::AllJudged { .. }) }),
            ),
            "the lifted copy is grabbed again, not passed over as already judged",
        );
        storage.close().await;
    }

    // Acceptance (Search missing): the on-demand per-artist auto-grab grabs
    // the artist's wanted albums now and records the same Grabbed track-history
    // gate the loop records, returning the run tally.
    #[tokio::test]
    async fn search_artist_missing_now_grabs_the_wanted_album() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (artist_id, _album_id, track_ids) = seed_artist_album_tracks(&storage, 2).await;
        seed_download_client(&storage).await;
        let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let collaborators = quiet_collaborators(&storage);
        let client = FakeDownloadClient::new();
        let artist = storage
            .artists()
            .by_id(artist_id)
            .await
            .expect("by_id")
            .expect("artist");

        let routed = qbit_router(&client);
        let summary =
            super::search_artist_missing_now(collaborators.as_ref(), &routed, &artist, at(10_000))
                .await;

        assert_eq!(1, summary.grabbed, "the one wanted album grabbed");
        assert_eq!(0, summary.errored, "no errors");
        assert_eq!(1, client.enqueued_count(), "one enqueue");
        for track_id in &track_ids {
            assert_eq!(
                1,
                grabbed_track_rows(&storage, *track_id).await,
                "every track carries a Grabbed row",
            );
        }
        storage.close().await;
    }

    #[tokio::test]
    async fn search_artist_missing_now_counts_one_error_when_its_plan_cannot_be_read() {
        const LOGGED: &str = "music search-missing failed for an artist";
        let capture = crate::acquire::shared::test::capture();
        let TestStorage { storage, dir: _dir } = storage().await;
        let (artist_id, _album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
        let collaborators = quiet_collaborators(&storage);
        let artist = storage
            .artists()
            .by_id(artist_id)
            .await
            .expect("by_id")
            .expect("artist");
        cider_test_support::fault::drop_table(&storage, "tracks").await;
        let logged_before = capture.text().matches(LOGGED).count();

        let routed = qbit_router(&FakeDownloadClient::new());
        let summary =
            super::search_artist_missing_now(collaborators.as_ref(), &routed, &artist, at(10_000))
                .await;

        assert_eq!(
            (
                cider_api::SearchMissingSummary {
                    errored: 1,
                    ..cider_api::SearchMissingSummary::default()
                },
                true,
            ),
            (
                summary,
                capture.text().matches(LOGGED).count() > logged_before
            ),
            "an unreadable plan is one error, logged",
        );
    }

    #[tokio::test]
    async fn the_music_loop_grabs_past_an_egress_blocked_client_to_the_next_capable_one() {
        let TestStorage { storage, dir: _dir } = storage().await;
        seed_artist_album_tracks(&storage, 2).await;
        let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        seed_client(
            &storage,
            DownloadClientKind::Qbittorrent,
            ALWAYS_BLOCKED_CLIENT_URL,
        )
        .await;
        let qbit = cider_test_support::mocks::qbittorrent_mock("cider", RELEASE_TITLE, "/dl").await;
        let qbit_id = seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
        let collaborators = quiet_collaborators(&storage);
        let clients = stored_clients(&storage);

        let metrics =
            music_search_once(&collaborators, &clients, no_throttle(), || at(10_000)).await;

        assert_eq!(
            (1, vec![qbit_id]),
            (metrics.grabbed, recorded_clients(&storage).await),
            "the album grab passes over the blocked client and lands on the next qBittorrent",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn music_search_missing_with_only_a_blocked_usenet_client_is_refused() {
        use cider_api::ArtistLibrary as _;

        let TestStorage { storage, dir: _dir } = storage().await;
        let (artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
        let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        seed_client(
            &storage,
            DownloadClientKind::Sabnzbd,
            ALWAYS_BLOCKED_CLIENT_URL,
        )
        .await;
        let collaborators = quiet_collaborators(&storage);

        let refusal = collaborators.search_missing(artist_id, at(10_000)).await;

        assert!(
            matches!(&refusal, Err(ImportError::EgressBlocked { detail })
                if detail.starts_with("download-client url")),
            "a Usenet client takes albums, so the only one being blocked refuses the verb, \
             got {refusal:?}",
        );
        assert_eq!(
            None,
            storage
                .activity_events()
                .latest_search_outcome(&[ActivitySubject::Album(album_id)])
                .await
                .expect("the outcome reads back")
                .map(|stored| stored.outcome),
            "a refused verb searches nothing",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn music_search_missing_takes_a_usenet_client_as_its_route() {
        use cider_api::ArtistLibrary as _;

        let TestStorage { storage, dir: _dir } = storage().await;
        let (artist_id, _album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
        seed_client(
            &storage,
            DownloadClientKind::Qbittorrent,
            ALWAYS_BLOCKED_CLIENT_URL,
        )
        .await;
        seed_client(
            &storage,
            DownloadClientKind::Soulseek,
            ALWAYS_BLOCKED_CLIENT_URL,
        )
        .await;
        storage
            .download_clients()
            .create(&NewDownloadClient {
                auth_kind: DownloadClientAuthKind::ApiKey,
                password: Some("sab-key".to_owned()),
                ..test_util::new_download_client(
                    "sab",
                    DownloadClientKind::Sabnzbd,
                    "http://127.0.0.1:8085",
                )
            })
            .await
            .expect("store the permitted SABnzbd");
        let collaborators = quiet_collaborators(&storage);

        let searched = collaborators.search_missing(artist_id, at(10_000)).await;

        assert!(
            matches!(&searched, Ok(Some(_))),
            "a permitted Usenet client takes albums, so the blocked torrent and Soulseek \
             clients refuse nothing, got {searched:?}",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn search_album_missing_now_searches_only_that_album_and_stamps_nothing() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
        let other = storage
            .albums()
            .create(&NewAlbum {
                artist_id,
                mb_id: None,
                title: "Meddle".to_owned(),
                release_type: ReleaseType::Album,
                released_at: Some(at(100)),
                monitored: true,
            })
            .await
            .expect("second album");
        storage
            .tracks()
            .create(&NewTrack {
                album_id: other.id,
                mb_id: None,
                disc_number: 1,
                track_number: 1,
                title: "Echoes".to_owned(),
                duration_ms: Some(200_000),
            })
            .await
            .expect("track");
        seed_download_client(&storage).await;
        let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let collaborators = quiet_collaborators(&storage);
        let client = FakeDownloadClient::new();
        let artist = storage
            .artists()
            .by_id(artist_id)
            .await
            .expect("by_id")
            .expect("artist");

        let routed = qbit_router(&client);
        let summary = super::search_album_missing_now(
            collaborators.as_ref(),
            &routed,
            &artist,
            album_id,
            at(10_000),
        )
        .await;

        let stamps = (
            storage
                .artists()
                .by_id(artist_id)
                .await
                .expect("by_id")
                .expect("artist")
                .last_search_at,
            storage
                .albums()
                .last_searched(artist_id)
                .await
                .expect("stamps"),
        );
        assert_eq!(
            ((1, 1), 1, (None, std::collections::HashMap::new())),
            (
                (summary.considered, summary.grabbed),
                client.enqueued_count(),
                stamps,
            ),
            "only the named album is searched and grabbed, and nothing is stamped",
        );
        storage.close().await;
    }

    async fn serve_album_torrent_slow_to_grab(
        tracks: &[&str],
        grab_fetch: std::time::Duration,
    ) -> MusicFixture {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, ResponseTemplate};

        let fixture = MusicFixture {
            indexer: MockServer::start().await,
            tracker: MockServer::start().await,
        };
        let files = numbered_flacs(tracks);
        let components: Vec<[&str; 1]> = files.iter().map(|file| [file.as_str()]).collect();
        let entries: Vec<(&[&str], u64)> = components
            .iter()
            .map(|component| (component.as_slice(), 30_000_000))
            .collect();
        let torrent = build_pack_torrent(RELEASE_TITLE, &entries);
        Mock::given(method("GET"))
            .and(path("/animals.torrent"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(torrent.clone()))
            .up_to_n_times(1)
            .with_priority(1)
            .mount(&fixture.tracker)
            .await;
        Mock::given(method("GET"))
            .and(path("/animals.torrent"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_bytes(torrent)
                    .set_delay(grab_fetch),
            )
            .mount(&fixture.tracker)
            .await;
        let link = format!("{}/animals.torrent", fixture.tracker.uri());
        let answer = feed(&[FeedItem {
            length: 400_000_000,
            ..torznab_item(RELEASE_TITLE, &link, 3040)
        }]);
        mount_search(&fixture.indexer, None, &answer, None).await;
        fixture
    }

    // Search-missing runs inline behind the router timeout, which drops the
    // request wherever it is. An album grab it already started must still end
    // recorded — the album's grab row and every track's `Grabbed` row — or the
    // open-grab gate cannot see the live download and the album is grabbed
    // again.
    #[tokio::test]
    async fn an_album_grab_the_request_timeout_cuts_off_still_records_its_tracks() {
        use std::time::Duration;

        const GRAB_FETCH: Duration = Duration::from_secs(3);
        // Past the search and its file-list check, while the grab's `.torrent`
        // fetch still waits.
        const REQUEST_CUT: Duration = Duration::from_secs(1);
        const RECORD_WAIT: Duration = Duration::from_secs(10);
        let TestStorage { storage, dir: _dir } = storage().await;
        let (artist_id, album_id, track_ids) = seed_artist_album_tracks(&storage, 2).await;
        seed_download_client(&storage).await;
        let fixture = serve_album_torrent_slow_to_grab(&["Track 1", "Track 2"], GRAB_FETCH).await;
        seed_indexer(&storage, "primary", &fixture.indexer).await;
        let collaborators = quiet_collaborators(&storage);
        let client = FakeDownloadClient::new();
        let artist = storage
            .artists()
            .by_id(artist_id)
            .await
            .expect("by_id")
            .expect("artist");
        let routed = qbit_router(&client);

        let request =
            super::search_artist_missing_now(collaborators.as_ref(), &routed, &artist, at(10_000));
        let cut = tokio::time::timeout(REQUEST_CUT, request).await;
        assert!(
            cut.is_err(),
            "the request is dropped while its album grab fetches the .torrent",
        );
        tokio::time::timeout(RECORD_WAIT, async {
            loop {
                let mut recorded = 0;
                for track_id in &track_ids {
                    recorded += grabbed_track_rows(&storage, *track_id).await;
                }
                if recorded == track_ids.len() {
                    return;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the cut-off album grab still records every track");

        assert_eq!(1, client.enqueued_count(), "the album is enqueued once");
        assert!(
            !album_is_wanted(&storage, album_id, at(10_100))
                .await
                .expect("wanted check"),
            "the album's grab row closes the open-grab gate, so it is not grabbed again",
        );
        storage.close().await;
    }

    // Acceptance: the on-demand auto-grab grabs nothing when the artist is already
    // satisfied (every track has a file → the album is not wanted).
    #[tokio::test]
    async fn search_artist_missing_now_is_a_noop_when_nothing_is_wanted() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (artist_id, _album_id, track_ids) = seed_artist_album_tracks(&storage, 1).await;
        storage
            .track_files()
            .insert(&cider_storage::test_util::track_file(
                track_ids[0],
                "/music/Pink Floyd/Animals/01 Track 1.flac".to_owned(),
                30_000_000,
                Some(QualityTier::Flac),
                None,
                at(5_000),
            ))
            .await
            .expect("track file");
        seed_download_client(&storage).await;
        let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let collaborators = quiet_collaborators(&storage);
        let client = FakeDownloadClient::new();
        let artist = storage
            .artists()
            .by_id(artist_id)
            .await
            .expect("by_id")
            .expect("artist");

        let routed = qbit_router(&client);
        let summary =
            super::search_artist_missing_now(collaborators.as_ref(), &routed, &artist, at(10_000))
                .await;

        assert_eq!(0, summary.grabbed, "a satisfied artist grabs nothing");
        assert_eq!(0, client.enqueued_count(), "no enqueue");
        storage.close().await;
    }

    // A release seen on the indexer that parses to no quality
    // tier is dropped before becoming a grab candidate, but is reported as
    // `unmatched` (not silently discarded) so a parser gap is diagnosable —
    // mirroring the TV loop's test.
    #[tokio::test]
    async fn tick_reports_an_unparseable_release_as_unmatched() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let _seeded = seed_artist_album_tracks(&storage, 2).await;
        seed_download_client(&storage).await;
        // No codec / source / resolution tokens, and the mock reports a non-music
        // release category, so no audio-category rescue applies: the release
        // scores no tier and cannot become a grab candidate.
        let indexer = tv_newznab_mock(
            "Pink Floyd Animals bootleg no quality tokens",
            RELEASE_MAGNET,
        )
        .await;
        seed_indexer(&storage, "primary", &indexer).await;
        let collaborators = quiet_collaborators(&storage);
        let client = FakeDownloadClient::new();

        let routed = qbit_router(&client);
        let metrics =
            music_search_once(&collaborators, &routed, no_throttle(), || at(10_000)).await;

        assert_eq!(1, metrics.considered, "the wanted album is considered");
        assert_eq!(0, metrics.grabbed, "the unparseable release is not grabbed");
        assert_eq!(1, metrics.unmatched, "it is surfaced as seen-but-unmatched");
        assert_eq!(1, metrics.rejected, "and counted as a rejected candidate");
        assert_eq!(0, client.enqueued_count(), "nothing is enqueued");
        storage.close().await;
    }

    // Acceptance: a fully-downloaded album (every track has a file) is not a grab
    // candidate.
    #[tokio::test]
    async fn fully_downloaded_album_is_not_grabbed() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (_artist_id, _album_id, track_ids) = seed_artist_album_tracks(&storage, 1).await;
        // Attach a file to the single track so the album is complete.
        let file = storage
            .track_files()
            .insert(&cider_storage::test_util::track_file(
                track_ids[0],
                "/music/Pink Floyd/Animals/01 Track 1.flac".to_owned(),
                30_000_000,
                Some(QualityTier::Flac),
                None,
                at(5_000),
            ))
            .await
            .expect("track file");
        assert!(file.id > 0);
        seed_download_client(&storage).await;
        let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let collaborators = quiet_collaborators(&storage);
        let client = FakeDownloadClient::new();

        let routed = qbit_router(&client);
        let metrics =
            music_search_once(&collaborators, &routed, no_throttle(), || at(10_000)).await;

        assert_eq!(
            0, metrics.considered,
            "a fully-downloaded album is not a candidate",
        );
        assert_eq!(0, metrics.grabbed, "nothing grabbed");
        assert_eq!(0, client.enqueued_count(), "no enqueue");
        storage.close().await;
    }

    // Acceptance (release-date gate): an album whose release date is still in the
    // future is not a search candidate — there is no release to find yet.
    #[tokio::test]
    async fn future_dated_album_is_not_searched() {
        let TestStorage { storage, dir: _dir } = storage().await;
        // Released at 20_000, well after the 10_000 tick.
        let _seeded = seed_artist_album_tracks_released(&storage, 2, Some(at(20_000))).await;
        seed_download_client(&storage).await;
        let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let collaborators = quiet_collaborators(&storage);
        let client = FakeDownloadClient::new();

        let routed = qbit_router(&client);
        let metrics =
            music_search_once(&collaborators, &routed, no_throttle(), || at(10_000)).await;

        assert_eq!(
            0, metrics.considered,
            "a future-dated album is not a search candidate",
        );
        assert_eq!(0, metrics.grabbed, "nothing grabbed");
        assert_eq!(0, client.enqueued_count(), "no enqueue");
        storage.close().await;
    }

    // Acceptance (partial-album freeze fix): after a partial import the album stays
    // frozen while its grab is open, and re-opens once the import loop flips the
    // grab to `imported`, so a still-file-less track is re-acquired on a later
    // cycle rather than being frozen forever by the first grab.
    #[tokio::test]
    async fn partial_album_re_opens_after_the_grab_is_imported() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (_artist_id, _album_id, track_ids) = seed_artist_album_tracks(&storage, 2).await;
        seed_download_client(&storage).await;
        let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let collaborators = quiet_collaborators(&storage);
        let client = FakeDownloadClient::new();

        // Tick 1: the wanted album is grabbed and an open grab is recorded.
        let routed = qbit_router(&client);
        let first = music_search_once(&collaborators, &routed, no_throttle(), || at(10_000)).await;
        assert_eq!(1, first.grabbed, "first tick grabs the album");

        // A PARTIAL import lands: track 1 gets a file, track 2 stays file-less.
        storage
            .track_files()
            .insert(&cider_storage::test_util::track_file(
                track_ids[0],
                "/music/Pink Floyd/Animals/01 Track 1.flac".to_owned(),
                30_000_000,
                Some(QualityTier::Flac),
                None,
                at(11_000),
            ))
            .await
            .expect("track file");

        // Tick 2 while the grab is still open: the album is frozen (a release is in
        // flight) — no re-grab, no duplicate download.
        let routed = qbit_router(&client);
        let within = music_search_once(&collaborators, &routed, no_throttle(), || at(12_000)).await;
        assert_eq!(0, within.grabbed, "an open grab freezes the album");
        assert_eq!(0, within.considered, "and it is not yet a candidate again");
        assert_eq!(1, client.enqueued_count(), "still exactly one enqueue");

        // The import loop flips the grab terminal on success.
        let open = storage
            .grab_history()
            .open_grabs()
            .await
            .expect("open grabs");
        assert_eq!(1, open.len(), "the first grab is still open");
        storage
            .grab_history()
            .mark_status(open[0].id, GrabStatus::Imported, 1_000)
            .await
            .expect("flip imported");

        // Tick 3: track 2 is still missing and no grab is open, so the album
        // re-opens and is re-grabbed.
        let routed = qbit_router(&client);
        let after = music_search_once(&collaborators, &routed, no_throttle(), || at(30_000)).await;
        assert_eq!(1, after.grabbed, "a re-opened partial album is re-grabbed");
        assert_eq!(
            2,
            client.enqueued_count(),
            "the album was grabbed again after the grab was imported",
        );
        storage.close().await;
    }

    // Acceptance: a track-less album (refresh loop has not populated it yet) is
    // not a grab candidate — there are no tracks to acquire.
    #[tokio::test]
    async fn track_less_album_is_not_grabbed() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let _seeded = seed_artist_album_tracks(&storage, 0).await;
        seed_download_client(&storage).await;
        let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let collaborators = quiet_collaborators(&storage);
        let client = FakeDownloadClient::new();

        let routed = qbit_router(&client);
        let metrics =
            music_search_once(&collaborators, &routed, no_throttle(), || at(10_000)).await;

        assert_eq!(
            TickMetrics::default(),
            metrics,
            "a track-less album is not a candidate",
        );
        assert_eq!(0, client.enqueued_count(), "no enqueue");
        storage.close().await;
    }

    // Acceptance: a second tick inside the recheck window does not
    // re-examine the artist — `last_search_at` gates the re-search.
    #[tokio::test]
    async fn tick_within_recheck_window_skips_the_artist() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let _seeded = seed_artist_album_tracks(&storage, 1).await;
        seed_download_client(&storage).await;
        // The indexer answers nothing → the first tick finds no release (considered
        // but not grabbed) and still stamps the artist.
        let _slskd = silent_source(&storage).await;
        let collaborators = quiet_collaborators(&storage);
        let client = FakeDownloadClient::new();
        let recheck = SignedDuration::from_hours(1);

        let routed = qbit_router(&client);
        let first = music_search_once(&collaborators, &routed, recheck, || at(10_000)).await;
        assert_eq!(1, first.considered, "first tick examines the wanted album");

        let routed = qbit_router(&client);
        let second = music_search_once(&collaborators, &routed, recheck, || at(10_001)).await;
        assert_eq!(
            TickMetrics::default(),
            second,
            "a tick inside the recheck window does not re-examine the artist",
        );
        storage.close().await;
    }

    // Acceptance: once the recheck window has elapsed, the artist
    // is examined again.
    #[tokio::test]
    async fn tick_after_recheck_window_re_examines_the_artist() {
        let TestStorage { storage, dir: _dir } = storage().await;
        // Two tracks, so the second empty search brings the album to no item fill.
        let _seeded = seed_artist_album_tracks(&storage, 2).await;
        seed_download_client(&storage).await;
        let _slskd = silent_source(&storage).await;
        let collaborators = quiet_collaborators(&storage);
        let client = FakeDownloadClient::new();
        let recheck = SignedDuration::from_hours(1);

        let routed = qbit_router(&client);
        let first = music_search_once(&collaborators, &routed, recheck, || at(10_000)).await;
        assert_eq!(1, first.considered, "first tick examines the wanted album");

        let routed = qbit_router(&client);
        let later = music_search_once(&collaborators, &routed, recheck, || at(13_601)).await;
        assert_eq!(
            1, later.considered,
            "a tick past the recheck window re-examines the artist",
        );
        storage.close().await;
    }

    // Two albums of one artist, both last searched 23 h 59 min ago on the daily
    // tier, so each is due in a minute: the albums searched by the tick 50
    // seconds on, and whether the second is searched by the one 5 minutes on.
    async fn sibling_searched_when_due(dead_post: bool) -> (usize, bool) {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (artist_id, album_id, _tracks) = seed_artist_album_tracks(&storage, 1).await;
        let sibling = storage
            .albums()
            .create(&NewAlbum {
                artist_id,
                mb_id: None,
                title: "The Wall".to_owned(),
                release_type: ReleaseType::Album,
                released_at: Some(at(100)),
                monitored: true,
            })
            .await
            .expect("the sibling album")
            .id;
        storage
            .tracks()
            .create(&NewTrack {
                album_id: sibling,
                mb_id: None,
                disc_number: 1,
                track_number: 1,
                title: "In the Flesh?".to_owned(),
                duration_ms: Some(200_000),
            })
            .await
            .expect("the sibling's track");
        let _slskd = silent_source(&storage).await;
        let posts = DeadPosts::serve(&storage).await;
        let collaborators = quiet_collaborators(&storage);
        let client = FakeDownloadClient::new();
        let routed = qbit_router(&client);
        let started = Timestamp::now().as_second();
        let last = at(started - 86_400 + 60);
        for id in [album_id, sibling] {
            storage
                .albums()
                .mark_searched(id, last)
                .await
                .expect("stamp the album");
        }
        storage
            .artists()
            .mark_searched(artist_id, last)
            .await
            .expect("stamp the artist");
        if dead_post {
            posts
                .retire(
                    &storage,
                    0,
                    GrabTarget {
                        kind: GrabTargetKind::Album,
                        id: album_id,
                    },
                    &[],
                )
                .await;
        }
        let four_hours = SignedDuration::from_hours(4);

        let early = music_search_once(&collaborators, &routed, four_hours, || at(started + 50))
            .await
            .considered;
        music_search_once(&collaborators, &routed, four_hours, || at(started + 300)).await;

        let stamp = storage
            .albums()
            .last_search_at(sibling)
            .await
            .expect("the sibling's stamp");
        storage.close().await;
        (early, stamp == Some(at(started + 300)))
    }

    #[tokio::test]
    async fn the_search_after_a_dead_post_does_not_hold_back_a_sibling_album_due_next() {
        assert_eq!(
            [(0, true), (1, true)],
            [
                sibling_searched_when_due(false).await,
                sibling_searched_when_due(true).await,
            ],
            "the dead post's album alone is searched early, and that search holds back no sibling",
        );
    }

    // The artist's run stamps the artist at its end, so a post that died while
    // the run went on leaves the artist stamped after it.
    #[tokio::test]
    async fn an_album_whose_usenet_post_died_mid_run_is_searched_again_at_the_next_tick() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (artist_id, album_id, _tracks) = seed_artist_album_tracks(&storage, 1).await;
        let _slskd = silent_source(&storage).await;
        let posts = DeadPosts::serve(&storage).await;
        let collaborators = quiet_collaborators(&storage);
        let client = FakeDownloadClient::new();
        let started = Timestamp::now();
        let minutes = |count| started + SignedDuration::from_mins(count);
        storage
            .albums()
            .mark_searched(album_id, minutes(-1))
            .await
            .expect("stamp the search that grabbed the dead post");

        posts
            .retire(
                &storage,
                0,
                GrabTarget {
                    kind: GrabTargetKind::Album,
                    id: album_id,
                },
                &[],
            )
            .await;
        storage
            .artists()
            .mark_searched(artist_id, minutes(1))
            .await
            .expect("the run stamps its artist at its end");
        let four_hours = SignedDuration::from_hours(4);
        let routed = qbit_router(&client);
        let next = music_search_once(&collaborators, &routed, four_hours, || minutes(5)).await;
        let after = music_search_once(&collaborators, &routed, four_hours, || minutes(10)).await;

        assert_eq!(
            (1, 0, cider_storage::ConsecutiveFailures::none()),
            (
                next.considered,
                after.considered,
                storage
                    .track_history()
                    .album_failures(album_id)
                    .await
                    .expect("the failure streak"),
            ),
            "the dead post backs the album off nothing and leaves it due once",
        );
        storage.close().await;
    }

    // Only a search re-arms the recheck throttle. The track-refresh walk visits
    // every monitored artist on every `rss_sync_secs` tick, so a refresh write
    // to `last_search_at` would keep every artist inside the 4 h default window
    // forever and the search loop would never consider an album.
    #[tokio::test]
    async fn refresh_tick_does_not_consume_the_search_throttle() {
        let TestStorage { storage, dir: _dir } = storage().await;
        // Two tracks, so the second empty search brings the album to no item fill.
        let _seeded = seed_artist_album_tracks(&storage, 2).await;
        seed_download_client(&storage).await;
        let _slskd = silent_source(&storage).await;
        let collaborators = quiet_collaborators(&storage);
        let client = FakeDownloadClient::new();
        let provider = cider_test_support::FakeMusicMetadataProvider::new();
        let recheck = SignedDuration::from_hours(4);

        let routed = qbit_router(&client);
        let first = music_search_once(&collaborators, &routed, recheck, || at(10_000)).await;
        assert_eq!(1, first.considered, "first tick examines the wanted album");

        // A refresh tick runs between the two searches; the second search comes
        // one second after the window opened by the first has elapsed.
        crate::music::refresh::refresh_once(
            &storage,
            &provider,
            &cider_events::NoopLibraryPublisher,
            at(20_000),
        )
        .await;

        let routed = qbit_router(&client);
        let later = music_search_once(&collaborators, &routed, recheck, || at(24_401)).await;
        assert_eq!(
            1, later.considered,
            "four hours after the last search the artist is due again, refresh tick or not",
        );
        storage.close().await;
    }

    async fn insert_open_album_grab(storage: &Storage, id: i64, external_id: &str) {
        storage
            .grab_history()
            .insert(&NewGrab {
                external_id: Some(external_id.to_owned()),
                media_target: Some(GrabTarget {
                    kind: GrabTargetKind::Album,
                    id,
                }),
                ..test_util::new_grab("rid-open", RELEASE_TITLE, at(3_000).as_second())
            })
            .await
            .expect("insert open grab");
    }

    #[tokio::test]
    async fn album_with_an_open_grab_is_not_wanted() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (_artist_id, album_id, _tracks) = seed_artist_album_tracks(&storage, 2).await;
        insert_open_album_grab(&storage, album_id, "hash-open").await;
        assert!(
            !album_is_wanted(&storage, album_id, at(10_000))
                .await
                .expect("wanted check"),
            "an album with a release in flight must not be re-grabbed",
        );
    }

    #[tokio::test]
    async fn album_re_opens_after_its_grab_is_imported() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (_artist_id, album_id, _tracks) = seed_artist_album_tracks(&storage, 2).await;
        insert_open_album_grab(&storage, album_id, "hash-open").await;
        let grab = storage.grab_history().newest_id().await.expect("its id");
        storage
            .grab_history()
            .mark_imported(&[grab], 1_000)
            .await
            .expect("flip imported");
        assert!(
            album_is_wanted(&storage, album_id, at(10_000))
                .await
                .expect("wanted check"),
            "an imported grab with a still-missing track re-opens the album",
        );
    }

    #[tokio::test]
    async fn album_re_opens_after_its_grab_fails() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (_artist_id, album_id, _tracks) = seed_artist_album_tracks(&storage, 2).await;
        insert_open_album_grab(&storage, album_id, "hash-open").await;
        storage
            .grab_history()
            .fail_by_client_handle(1, "hash-open", "stalled", 1_000)
            .await
            .expect("flip failed");
        assert!(
            album_is_wanted(&storage, album_id, at(10_000))
                .await
                .expect("wanted check"),
            "a failed grab re-opens the album for another attempt",
        );
    }

    #[tokio::test]
    async fn an_album_deleted_after_planning_is_not_wanted() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (_artist_id, album_id, _tracks) = seed_artist_album_tracks(&storage, 2).await;
        storage
            .albums()
            .delete(album_id)
            .await
            .expect("delete album");
        assert!(
            !album_is_wanted(&storage, album_id, at(10_000))
                .await
                .expect("wanted check"),
            "an album whose row is gone is not searched",
        );
    }

    // A file-less track made optional (not on the standard edition) no longer
    // makes its album wanted; wanting it again does.
    #[tokio::test]
    async fn an_album_missing_only_optional_tracks_is_not_wanted_until_one_is_wanted_again() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (_artist_id, album_id, tracks) = seed_artist_album_tracks(&storage, 2).await;
        storage
            .track_files()
            .insert(&cider_storage::test_util::track_file(
                tracks[0],
                "/music/Pink Floyd/Animals/01 Track 1.flac".to_owned(),
                30_000_000,
                Some(QualityTier::Flac),
                None,
                at(5_000),
            ))
            .await
            .expect("track file");
        let before = album_is_wanted(&storage, album_id, at(10_000))
            .await
            .expect("wanted check");
        storage
            .tracks()
            .mark_edition_extras(album_id, &[tracks[1]], at(6_000))
            .await
            .expect("mark optional");
        let optional = album_is_wanted(&storage, album_id, at(10_000))
            .await
            .expect("wanted check");
        storage
            .tracks()
            .set_edition_extra(album_id, tracks[1], cider_core::EditionExtra::Wanted)
            .await
            .expect("want again");
        let wanted_again = album_is_wanted(&storage, album_id, at(10_000))
            .await
            .expect("wanted check");

        assert_eq!(
            (true, false, true),
            (before, optional, wanted_again),
            "the album is wanted for its missing track, not once that track is optional, \
             and again once the operator wants it",
        );
    }

    fn peer_folder_drifted() -> DownloadError {
        DownloadError::CopyRefused {
            reason: "the soulseek peer folder drifted since it was matched".to_owned(),
            fault: cider_download::CopyFault::Peer,
        }
    }

    fn peer_silent() -> DownloadError {
        DownloadError::CopyRefused {
            reason: "the soulseek peer did not answer the folder listing".to_owned(),
            fault: cider_download::CopyFault::Peer,
        }
    }

    #[derive(Clone)]
    struct RefusesEveryGrab {
        inner: FakeDownloadClient,
        refusal: fn() -> DownloadError,
    }

    impl RefusesEveryGrab {
        fn new(refusal: fn() -> DownloadError) -> Self {
            Self {
                inner: FakeDownloadClient::new(),
                refusal,
            }
        }
    }

    #[async_trait]
    impl DownloadClient for RefusesEveryGrab {
        fn id(&self) -> DownloadClientId {
            self.inner.id()
        }

        fn name(&self) -> &str {
            self.inner.name()
        }

        fn endpoint(&self) -> ClientEndpoint {
            self.inner.endpoint()
        }

        async fn enqueue(&self, _request: EnqueueRequest) -> Result<DownloadHandle, DownloadError> {
            Err((self.refusal)())
        }

        async fn queue(&self) -> Result<Vec<QueueItem>, DownloadError> {
            self.inner.queue().await
        }

        async fn pause(&self, handle: &DownloadHandle) -> Result<(), DownloadError> {
            self.inner.pause(handle).await
        }

        async fn resume(&self, handle: &DownloadHandle) -> Result<(), DownloadError> {
            self.inner.resume(handle).await
        }

        async fn remove(
            &self,
            handle: &DownloadHandle,
            delete_files: bool,
        ) -> Result<(), DownloadError> {
            self.inner.remove(handle, delete_files).await
        }

        async fn finished_output(
            &self,
            handle: &DownloadHandle,
        ) -> Result<Option<FinishedOutput>, DownloadError> {
            self.inner.finished_output(handle).await
        }

        async fn health(&self) -> Result<(), DownloadError> {
            self.inner.health().await
        }

        async fn default_save_path(&self) -> Result<PathBuf, DownloadError> {
            self.inner.default_save_path().await
        }

        fn network_session(&self) -> Option<&dyn NetworkSession> {
            None
        }
    }

    #[derive(Clone)]
    struct UnmonitorsArtistOnEnqueue {
        inner: FakeDownloadClient,
        storage: Storage,
        artist_id: i64,
    }

    #[async_trait]
    impl DownloadClient for UnmonitorsArtistOnEnqueue {
        fn id(&self) -> DownloadClientId {
            self.inner.id()
        }

        fn name(&self) -> &str {
            self.inner.name()
        }

        fn endpoint(&self) -> ClientEndpoint {
            self.inner.endpoint()
        }

        async fn enqueue(&self, request: EnqueueRequest) -> Result<DownloadHandle, DownloadError> {
            let handle = self.inner.enqueue(request).await;
            self.storage
                .artists()
                .update(
                    self.artist_id,
                    &ArtistUpdate {
                        monitored: Some(false),
                        ..ArtistUpdate::default()
                    },
                )
                .await
                .expect("the operator unmonitors the artist");
            handle
        }

        async fn queue(&self) -> Result<Vec<QueueItem>, DownloadError> {
            self.inner.queue().await
        }

        async fn pause(&self, handle: &DownloadHandle) -> Result<(), DownloadError> {
            self.inner.pause(handle).await
        }

        async fn resume(&self, handle: &DownloadHandle) -> Result<(), DownloadError> {
            self.inner.resume(handle).await
        }

        async fn remove(
            &self,
            handle: &DownloadHandle,
            delete_files: bool,
        ) -> Result<(), DownloadError> {
            self.inner.remove(handle, delete_files).await
        }

        async fn finished_output(
            &self,
            handle: &DownloadHandle,
        ) -> Result<Option<FinishedOutput>, DownloadError> {
            self.inner.finished_output(handle).await
        }

        async fn health(&self) -> Result<(), DownloadError> {
            self.inner.health().await
        }

        async fn default_save_path(&self) -> Result<PathBuf, DownloadError> {
            self.inner.default_save_path().await
        }

        fn network_session(&self) -> Option<&dyn NetworkSession> {
            None
        }
    }

    // The loop plans all of an artist's albums before searching the first, so an
    // operator who unmonitors the artist mid-backfill must still stop every grab
    // the tick has not made yet — not only the albums of artists it has not
    // reached.
    #[tokio::test]
    async fn unmonitoring_an_artist_mid_tick_stops_its_remaining_grabs() {
        const MEDDLE_RG: &str = "a1b2c3d4-0000-4000-8000-000000000002";
        let TestStorage { storage, dir: _dir } = storage().await;
        let (artist_id, _animals_id, _tracks) = seed_artist_album_tracks(&storage, 1).await;
        let meddle = storage
            .albums()
            .create(&NewAlbum {
                artist_id,
                mb_id: Some(cider_core::MbId::try_from(MEDDLE_RG).expect("rg mbid")),
                title: "Meddle".to_owned(),
                release_type: ReleaseType::Album,
                released_at: Some(at(100)),
                monitored: true,
            })
            .await
            .expect("second album");
        storage
            .tracks()
            .create(&NewTrack {
                album_id: meddle.id,
                mb_id: None,
                disc_number: 1,
                track_number: 1,
                title: "Echoes".to_owned(),
                duration_ms: Some(200_000),
            })
            .await
            .expect("second album track");
        seed_download_client(&storage).await;
        // Each album has a correctly named release of its own, so what stops the
        // second grab is the unmonitor — not the release-identity rule refusing
        // the first album's release for the second.
        let fixture = serve_music_torrents(&[
            MusicTorrent {
                slug: "animals",
                title: RELEASE_TITLE,
                seeders: 80,
                files: numbered_flacs(&["Track 1"]),
            },
            MusicTorrent {
                slug: "meddle",
                title: "Pink Floyd - Meddle (1971) [FLAC]",
                seeders: 80,
                files: numbered_flacs(&["Echoes"]),
            },
        ])
        .await;
        seed_indexer(&storage, "primary", &fixture.indexer).await;
        let collaborators = quiet_collaborators(&storage);
        let fake = FakeDownloadClient::new();
        let client = UnmonitorsArtistOnEnqueue {
            inner: fake.clone(),
            storage: storage.clone(),
            artist_id,
        };

        let routed = qbit_router(&client);
        let metrics =
            music_search_once(&collaborators, &routed, no_throttle(), || at(10_000)).await;

        assert_eq!(
            1, metrics.grabbed,
            "only the album grabbed before the unmonitor landed is grabbed",
        );
        assert_eq!(
            1,
            fake.enqueued_count(),
            "nothing is enqueued after the unmonitor"
        );
        storage.close().await;
    }

    use wiremock::matchers::{method, path, path_regex};
    use wiremock::{Mock, ResponseTemplate};

    // The two audio filenames under it fuzzy-match the seeded album's track titles ("Track 1"/"Track 2"), and both tier FLAC so the matcher's count, format, and fuzzy gates all pass.
    const SLSK_PEER: &str = "peerA";
    const SLSK_FOLDER: &str = "Music/Pink Floyd - Animals";
    // Recomputed here as a literal so the test asserts the grab keyed the folder, never a per-file row.
    const SLSK_BATCH_ID: &str = "slsk://peerA/Music%2FPink%20Floyd%20-%20Animals";

    fn slsk_search_body() -> serde_json::Value {
        serde_json::json!({
            "id": "search-1",
            "isComplete": true,
            "responses": [{
                "username": SLSK_PEER,
                "hasFreeUploadSlot": true,
                "uploadSpeed": 500_000,
                "queueLength": 0,
                "files": [
                    {"filename": format!("{SLSK_FOLDER}/01 Track 1.flac"), "size": 30_000_000, "bitRate": 1000},
                    {"filename": format!("{SLSK_FOLDER}/02 Track 2.flac"), "size": 31_000_000, "bitRate": 1000}
                ]
            }]
        })
    }

    fn slsk_downloads_body(state1: &str, state2: &str) -> serde_json::Value {
        serde_json::json!([{
            "username": SLSK_PEER,
            "directories": [{
                "directory": SLSK_FOLDER,
                "files": [
                    {"id": "f1", "filename": "01 Track 1.flac", "state": state1, "size": 30_000_000, "bytesTransferred": 30_000_000},
                    {"id": "f2", "filename": "02 Track 2.flac", "state": state2, "size": 31_000_000, "bytesTransferred": 31_000_000}
                ]
            }]
        }])
    }

    async fn mount_slsk_search(server: &MockServer) {
        Mock::given(method("POST"))
            .and(path("/api/v0/searches"))
            .respond_with(ResponseTemplate::new(201).set_body_json(slsk_search_body()))
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path_regex(r"^/api/v0/searches/.+$"))
            .respond_with(ResponseTemplate::new(200).set_body_json(slsk_search_body()))
            .mount(server)
            .await;
        Mock::given(method("DELETE"))
            .and(path_regex(r"^/api/v0/searches/.+$"))
            .respond_with(ResponseTemplate::new(200))
            .mount(server)
            .await;
    }

    // The pre-enqueue directory listing (the folder's two audio files, so the fail-closed count gate sees 2 == the matched expectation).
    async fn mount_slsk_transfers(server: &MockServer, downloads: serde_json::Value) {
        Mock::given(method("POST"))
            .and(path(format!("/api/v0/users/{SLSK_PEER}/directory")))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                    "name": SLSK_FOLDER,
                    "fileCount": 2,
                    "files": [
                        {"filename": "01 Track 1.flac", "size": 30_000_000},
                        {"filename": "02 Track 2.flac", "size": 31_000_000}
                    ]
                }])),
            )
            .mount(server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v0/transfers/downloads/batches"))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "batch": {"id": "6f0d3c8e-5a43-4c1e-9d9b-2f1c0a7b8e11", "username": "peer", "transfers": []},
                "failures": []
            })))
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v0/transfers/downloads"))
            .respond_with(ResponseTemplate::new(200).set_body_json(downloads))
            .mount(server)
            .await;
    }

    // A Soulseek indexer answering every search with nothing, so a tick has a
    // source to ask and finds no release.
    async fn silent_source(storage: &Storage) -> MockServer {
        let slskd = item::slskd_answering(&[]).await;
        seed_soulseek_indexer(storage, &slskd).await;
        slskd
    }

    async fn seed_soulseek_indexer(storage: &Storage, server: &MockServer) {
        storage
            .indexers()
            .create(&test_util::new_indexer(
                "slskd",
                TrackerKind::Soulseek,
                &server.uri(),
                &[],
            ))
            .await
            .expect("soulseek indexer");
    }

    async fn seed_soulseek_download_client(storage: &Storage, server: &MockServer) {
        storage
            .download_clients()
            .create(&NewDownloadClient {
                password: Some("k".to_owned()),
                downloads_dir: Some("/downloads".to_owned()),
                ..test_util::new_download_client(
                    "slskd",
                    DownloadClientKind::Soulseek,
                    &server.uri(),
                )
            })
            .await
            .expect("soulseek download client");
    }

    // The runtime dial guard refuses `127.0.0.1` under the fail-closed default.
    fn permissive_egress() -> cider_common::settings_validation::EgressPolicy {
        cider_common::settings_validation::EgressPolicy::new(true)
    }

    // Acceptance: a wanted album whose MusicBrainz
    // tracklist matches a Soulseek folder is grabbed end-to-end — the search loop
    // fans out the slskd indexer, the matcher groups the per-file hits into a
    // folder candidate, it routes to the REAL SoulseekDownloadClient by capability
    // (PeerFolder -> soulseek), grabs as a whole-folder batch, records the typed
    // ALBUM grab (the no-double-grab gate) + the per-track Grabbed records, and
    // the batch is visible in queue().
    #[tokio::test]
    async fn soulseek_engine_loop_grabs_a_matched_folder_end_to_end() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (_artist_id, album_id, track_ids) = seed_artist_album_tracks(&storage, 2).await;

        let search_server = MockServer::start().await;
        mount_slsk_search(&search_server).await;
        seed_soulseek_indexer(&storage, &search_server).await;

        let transfers_server = MockServer::start().await;
        mount_slsk_transfers(
            &transfers_server,
            slsk_downloads_body("Completed, Succeeded", "Completed, Succeeded"),
        )
        .await;
        seed_soulseek_download_client(&storage, &transfers_server).await;

        let collaborators = quiet_collaborators(&storage);
        let clients = stored_clients(&storage);

        let metrics =
            music_search_once(&collaborators, &clients, no_throttle(), || at(10_000)).await;

        assert_eq!(1, metrics.considered, "the wanted album is considered");
        assert_eq!(
            1, metrics.grabbed,
            "the matched Soulseek folder is grabbed once"
        );
        assert_eq!(0, metrics.errored, "no grab error");

        // The grab is the whole folder (a per-file row would carry a different
        // batch id), keyed to the ALBUM target on the Soulseek client row.
        let open = storage
            .grab_history()
            .open_grabs()
            .await
            .expect("open grabs");
        assert_eq!(1, open.len(), "exactly one open grab");
        let grab = &open[0];
        assert_eq!(
            Some(SLSK_BATCH_ID.to_owned()),
            grab.external_id,
            "the grab keyed the whole folder batch, not a per-file row",
        );
        assert_eq!(
            Some(cider_storage::GrabTarget {
                kind: GrabTargetKind::Album,
                id: album_id,
            }),
            grab.media_target,
            "the grab records the typed ALBUM target",
        );

        // Every track of the album carries its Grabbed record.
        for track_id in &track_ids {
            assert_eq!(
                1,
                grabbed_track_rows(&storage, *track_id).await,
                "every track carries one Grabbed row",
            );
        }

        // The batch is visible on the live queue via the same download client row.
        let search = cider_search::SearchService::new(&storage, dialling_cache());
        let items = search.queue().await.expect("queue");
        assert_eq!(1, items.len(), "the grabbed batch is visible in queue()");
        assert_eq!(
            SLSK_BATCH_ID, items[0].id,
            "the visible queue item is this grab's folder batch",
        );
        storage.close().await;
    }

    // The folder is passed over before the pick: nothing is
    // grabbed or failed, the search records that no client could take it, and
    // the next tick searches the album again.
    #[tokio::test]
    async fn a_soulseek_folder_with_no_soulseek_client_is_skipped() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (_artist_id, album_id, track_ids) = seed_artist_album_tracks(&storage, 2).await;
        let search_server = MockServer::start().await;
        mount_slsk_search(&search_server).await;
        seed_soulseek_indexer(&storage, &search_server).await;
        let qbit = FakeDownloadClient::new();
        let clients = qbit_router(&qbit);
        let collaborators = quiet_collaborators(&storage);

        let first = music_search_once(&collaborators, &clients, no_throttle(), || at(10_000)).await;
        let second =
            music_search_once(&collaborators, &clients, no_throttle(), || at(10_060)).await;

        let passed_over = TickMetrics {
            considered: 1,
            rejected: 1,
            ..TickMetrics::default()
        };
        let mut failed = Vec::new();
        for track_id in &track_ids {
            failed.push(failed_track_rows(&storage, *track_id).await);
        }
        assert_eq!(
            (
                [passed_over, passed_over],
                0,
                vec![0; track_ids.len()],
                Some(cider_storage::TargetSearchOutcome::NoCapableClient { candidates: 1 }),
            ),
            (
                [first, second],
                qbit.enqueued_count(),
                failed,
                storage
                    .activity_events()
                    .latest_search_outcome(&[cider_storage::ActivitySubject::Album(album_id)])
                    .await
                    .expect("the outcome reads back")
                    .map(|stored| stored.outcome),
            ),
            "the folder is passed over on both ticks with no grab and no failure row",
        );
        storage.close().await;
    }

    // A Soulseek folder is the same release as an earlier grab of the same peer and folder, whatever release id that grab recorded.
    #[tokio::test]
    async fn a_soulseek_folder_the_running_matcher_judged_is_not_grabbed_again() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (_artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
        let search_server = MockServer::start().await;
        mount_slsk_search(&search_server).await;
        seed_soulseek_indexer(&storage, &search_server).await;
        let transfers_server = MockServer::start().await;
        mount_slsk_transfers(
            &transfers_server,
            slsk_downloads_body("Completed, Succeeded", "Completed, Succeeded"),
        )
        .await;
        seed_soulseek_download_client(&storage, &transfers_server).await;
        let repo = storage.grab_history();
        repo.insert(&NewGrab {
            external_id: Some(SLSK_BATCH_ID.to_owned()),
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Album,
                id: album_id,
            }),
            status: GrabStatus::Failed,
            ..test_util::new_grab("rid-of-an-earlier-listing", "Pink Floyd - Animals", 1)
        })
        .await
        .expect("earlier grab");
        repo.stamp_matcher_version(
            1,
            SLSK_BATCH_ID,
            album_id,
            MatcherVersion::new(cider_import::MATCHER_VERSION),
        )
        .await
        .expect("stamp");
        let collaborators = quiet_collaborators(&storage);
        let clients = stored_clients(&storage);

        let metrics =
            music_search_once(&collaborators, &clients, no_throttle(), || at(10_000)).await;

        assert_eq!(
            (1, 0, 1, 0),
            (
                metrics.considered,
                metrics.grabbed,
                metrics.rejected,
                repo.open_grabs().await.expect("open grabs").len(),
            ),
            "the judged peer folder is left ungrabbed",
        );
        storage.close().await;
    }

    const OTHER_PEER: &str = "peerB";
    const OTHER_PEER_COPY: &str = "Share/Pink Floyd - Animals";
    const OTHER_PEER_DELUXE: &str = "Share/Pink Floyd - Animals (Deluxe)";

    async fn mount_other_peer_search(server: &MockServer) {
        let files = |folder: &str| {
            serde_json::json!([
                {"filename": format!("{folder}/01 Track 1.flac"), "size": 30_000_000, "bitRate": 1000},
                {"filename": format!("{folder}/02 Track 2.flac"), "size": 31_000_000, "bitRate": 1000}
            ])
        };
        let mut all = files(OTHER_PEER_COPY);
        if let (Some(copy), Some(deluxe)) =
            (all.as_array_mut(), files(OTHER_PEER_DELUXE).as_array())
        {
            copy.extend(deluxe.iter().cloned());
        }
        let body = serde_json::json!({
            "id": "search-1",
            "isComplete": true,
            "responses": [{
                "username": OTHER_PEER,
                "hasFreeUploadSlot": true,
                "uploadSpeed": 500_000,
                "queueLength": 0,
                "files": all
            }]
        });
        Mock::given(method("POST"))
            .and(path("/api/v0/searches"))
            .respond_with(ResponseTemplate::new(201).set_body_json(body.clone()))
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path_regex(r"^/api/v0/searches/.+$"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(server)
            .await;
        Mock::given(method("DELETE"))
            .and(path_regex(r"^/api/v0/searches/.+$"))
            .respond_with(ResponseTemplate::new(200))
            .mount(server)
            .await;
    }

    #[derive(Debug, PartialEq, Eq)]
    struct PeerCopy {
        peer: String,
        folder: String,
    }

    async fn grabbed_after_peer_a(status: GrabStatus) -> Option<PeerCopy> {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (_artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
        let search_server = MockServer::start().await;
        mount_other_peer_search(&search_server).await;
        seed_soulseek_indexer(&storage, &search_server).await;
        let transfers_server = MockServer::start().await;
        seed_soulseek_download_client(&storage, &transfers_server).await;
        let repo = storage.grab_history();
        repo.insert(&NewGrab {
            external_id: Some(SLSK_BATCH_ID.to_owned()),
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Album,
                id: album_id,
            }),
            status,
            ..test_util::new_grab("rid-of-peer-a", "Pink Floyd - Animals", 1)
        })
        .await
        .expect("peer A's grab");
        repo.stamp_matcher_version(
            1,
            SLSK_BATCH_ID,
            album_id,
            MatcherVersion::new(cider_import::MATCHER_VERSION),
        )
        .await
        .expect("peer A's verdict");
        let fake = FakeDownloadClient::new();
        let clients = one_client(DownloadClientKind::Soulseek, &fake);
        let collaborators = quiet_collaborators(&storage);

        music_search_once(&collaborators, &clients, no_throttle(), || at(10_000)).await;

        storage.close().await;
        fake.last_enqueued_url().map(|url| {
            match cider_search::parse_release_url(&url).expect("an enqueued link parses") {
                cider_download::ReleaseUrl::PeerFolder { peer, remote_dir } => PeerCopy {
                    peer,
                    folder: remote_dir,
                },
                other => panic!("a peer folder is enqueued, not {other:?}"),
            }
        })
    }

    fn other_peer_link(folder: &str) -> PeerCopy {
        PeerCopy {
            peer: OTHER_PEER.to_owned(),
            folder: folder.to_owned(),
        }
    }

    #[tokio::test]
    async fn an_imported_folder_name_is_a_verdict_on_every_peers_copy() {
        assert_eq!(
            Some(other_peer_link(OTHER_PEER_DELUXE)),
            grabbed_after_peer_a(GrabStatus::Imported).await,
            "peer B's copy of the imported folder is passed over for its Deluxe folder",
        );
    }

    #[tokio::test]
    async fn a_failed_folder_does_not_stop_another_peers_copy() {
        assert_eq!(
            Some(other_peer_link(OTHER_PEER_COPY)),
            grabbed_after_peer_a(GrabStatus::Failed).await,
            "peer B's copy of the folder peer A's failed grab had is grabbed",
        );
    }

    // Acceptance: a grabbed folder batch whose transfers go errored is retired by the
    // reconciler, its release blocklisted, and the no-double-grab gate reopens so
    // the album is a search candidate again (the blocklisted release aside).
    #[tokio::test]
    async fn soulseek_failure_path_reconciler_retires_blocklists_and_reopens() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (_artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;

        let search_server = MockServer::start().await;
        mount_slsk_search(&search_server).await;
        seed_soulseek_indexer(&storage, &search_server).await;

        // The batch's transfers go errored: every file terminally fails, so the
        // batch aggregates Errored.
        let transfers_server = MockServer::start().await;
        mount_slsk_transfers(
            &transfers_server,
            slsk_downloads_body("Completed, Errored", "Completed, Errored"),
        )
        .await;
        seed_soulseek_download_client(&storage, &transfers_server).await;

        let collaborators = quiet_collaborators(&storage);
        let clients = stored_clients(&storage);

        // Tick 1: the folder is matched and grabbed; the open grab freezes the
        // album (the no-double-grab gate is closed while a release is in flight).
        let first = music_search_once(&collaborators, &clients, no_throttle(), || at(10_000)).await;
        assert_eq!(1, first.grabbed, "the matched folder is grabbed");
        assert!(
            !album_is_wanted(&storage, album_id, at(10_100))
                .await
                .expect("wanted check"),
            "the open grab freezes the album",
        );

        // Capture the open grab's release id for the blocklist assertion.
        let open = storage
            .grab_history()
            .open_grabs()
            .await
            .expect("open grabs");
        assert_eq!(1, open.len(), "one open grab before reconcile");
        let release_id = open[0].release_id.clone();

        // Reconcile: the loop reads the live queue through the REAL
        // Soulseek client (the batch reports Errored) and retires the stuck grab.
        // `reconcile_open_grabs` is the loop's per-tick core, reached here through
        // reconcile's test module. The first errored read takes the grab's one retry of
        // its timed-out files (there are none), so the second tick retires it.
        // Client-side removal is disabled so no DELETE round-trip is needed.
        let search = cider_search::SearchService::new(&storage, dialling_cache());
        let items = search.queue().await.expect("queue");
        assert_eq!(1, items.len(), "the errored batch is on the live queue");
        let grabs = storage
            .grab_history()
            .open_grabs()
            .await
            .expect("open grabs");
        let config = crate::reconcile::ReconcileConfig {
            stall_ttl_secs: 3600,
            removal_grace_secs: 3600,
            soulseek_removal_grace_secs: 21600,
            remove_failed_from_client: false,
        };
        for _tick in 0..2 {
            crate::reconcile::test::open_grabs_pass(&storage, &search, &items, &grabs, &config, 0)
                .await;
        }

        // The grab retired (no longer open) and — an errored batch being a real
        // release-quality signal — the release is blocklisted.
        assert!(
            storage
                .grab_history()
                .open_grabs()
                .await
                .expect("open grabs")
                .is_empty(),
            "the stuck grab is retired",
        );
        assert!(
            storage
                .blocklist()
                .release_ids()
                .await
                .expect("release_ids")
                .contains(release_id.as_str()),
            "the errored release is blocklisted",
        );

        // The no-double-grab gate REOPENS: the album is wanted again...
        assert!(
            album_is_wanted(&storage, album_id, at(20_000))
                .await
                .expect("wanted check"),
            "retiring the grab reopens the album for another attempt",
        );

        // (Reopen is proven above by `album_is_wanted` flipping back to true once
        // the grab retired. The specific release is now blocklisted, so the album
        // is free to acquire a DIFFERENT release on a later cycle, never frozen
        // forever; a peer's fault writes no per-track `Failed` history, so no
        // failure backoff delays that cycle.)
        storage.close().await;
    }

    // Acceptance: the manual album release search — `ArtistLibrary::
    // search_album`, the seam behind the picker — merges the Soulseek album leg
    // into the ranked releases instead of returning torrents only. A wanted album
    // with a torrent indexer AND a Soulseek indexer whose peer offers the album's
    // folder returns BOTH sources; the matched folder view carries its
    // `expected_audio_count` as informational search output.
    #[tokio::test]
    async fn search_album_merges_the_soulseek_leg_with_torrents() {
        use cider_api::music_routes::port::ArtistLibrary;

        let TestStorage { storage, dir: _dir } = storage().await;
        let (artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;

        // A torrent (newznab) indexer serving the FLAC release for the album query.
        let torrent = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &torrent).await;

        // A Soulseek indexer whose peer offers the album's two FLAC files under one
        // folder; the matcher groups the per-file hits into a folder candidate.
        let search_server = MockServer::start().await;
        mount_slsk_search(&search_server).await;
        seed_soulseek_indexer(&storage, &search_server).await;

        let collaborators = quiet_collaborators(&storage);

        let releases = collaborators
            .search_album(artist_id, album_id)
            .await
            .expect("search_album")
            .releases;

        // The torrent release survives (the torrent fan-out still runs)...
        assert!(
            releases
                .iter()
                .any(|release| release.title == RELEASE_TITLE),
            "the torrent release is present in the merged picker result",
        );
        // ...alongside the matched Soulseek folder. A Soulseek folder
        // view is the only release carrying `expected_audio_count` (`None` for
        // torrents), so it is the unambiguous discriminator.
        let soulseek = releases
            .iter()
            .find(|release| release.expected_audio_count.is_some())
            .expect("the matched Soulseek folder is merged into the picker result");
        assert_eq!(
            Some(2),
            soulseek.expected_audio_count,
            "the merged Soulseek ReleaseView carries its match-time \
             expected_audio_count as informational output (persisted server-side \
             for the grab gate)",
        );

        storage.close().await;
    }

    #[tokio::test]
    async fn the_picker_does_not_offer_a_folder_an_open_grab_holds() {
        use cider_api::music_routes::port::ArtistLibrary;

        let TestStorage { storage, dir: _dir } = storage().await;
        let (artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
        let search_server = MockServer::start().await;
        mount_slsk_search(&search_server).await;
        seed_soulseek_indexer(&storage, &search_server).await;
        let transfers_server = MockServer::start().await;
        seed_soulseek_download_client(&storage, &transfers_server).await;
        storage
            .grab_history()
            .insert(&NewGrab {
                external_id: Some(SLSK_BATCH_ID.to_owned()),
                media_target: Some(GrabTarget {
                    kind: GrabTargetKind::Album,
                    id: album_id,
                }),
                ..test_util::new_grab("rid-of-the-open-grab", "Pink Floyd - Animals", 1)
            })
            .await
            .expect("the open grab");
        let collaborators = quiet_collaborators(&storage);

        let offered: Vec<String> = collaborators
            .search_album(artist_id, album_id)
            .await
            .expect("the picker search succeeds")
            .releases
            .into_iter()
            .map(|release| release.title)
            .collect();

        assert_eq!(
            Vec::<String>::new(),
            offered,
            "the folder the open grab holds is not offered",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn the_picker_names_a_failed_soulseek_leg_among_its_failures() {
        use cider_api::music_routes::port::ArtistLibrary;

        let TestStorage { storage, dir: _dir } = storage().await;
        let (artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
        let torrent = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &torrent).await;
        let search_server = MockServer::start().await;
        mount_slsk_search(&search_server).await;
        seed_soulseek_indexer(&storage, &search_server).await;
        // The leg records each matched folder's file count, so it fails here.
        cider_test_support::drop_table(&storage, "soulseek_match_expectations").await;
        let collaborators = quiet_collaborators(&storage);

        let found = collaborators
            .search_album(artist_id, album_id)
            .await
            .expect("the picker search succeeds");

        // A release is compared by its title alone: its score and links are
        // the torrent fixture's.
        assert_eq!(
            (
                vec![RELEASE_TITLE.to_owned()],
                vec![cider_search::IndexerFailureView {
                    indexer: "Soulseek".to_owned(),
                    reason: "Soulseek search failed".to_owned(),
                }],
            ),
            (
                found
                    .releases
                    .into_iter()
                    .map(|release| release.title)
                    .collect::<Vec<_>>(),
                found.failures,
            ),
            "the torrent release is offered and the failed Soulseek leg is named in plain words",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_hanging_torrent_indexer_does_not_cost_search_missing_the_soulseek_folder() {
        use std::time::Duration;

        use crate::acquire::strategy::MediaAcquisition as _;

        // The healthy search must fit inside the budget on a loaded machine too:
        // it takes milliseconds on an idle one, but 2 s has proved too tight.
        const BUDGET: Duration = Duration::from_secs(5);
        const STALL: Duration = Duration::from_secs(10);
        let TestStorage { storage, dir: _dir } = storage().await;
        let (artist_id, _album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
        let hanging = serve_empty_searches(STALL, Duration::ZERO).await;
        seed_indexer(&storage, "hanging", &hanging).await;
        let search_server = MockServer::start().await;
        mount_slsk_search(&search_server).await;
        seed_soulseek_indexer(&storage, &search_server).await;
        let collaborators = quiet_collaborators(&storage);
        let strategy = super::MusicAcquisition::new(collaborators.as_ref(), &no_clients());
        let artist = storage
            .artists()
            .by_id(artist_id)
            .await
            .expect("the seeded artist is readable")
            .expect("the seeded artist exists");
        let subs = strategy
            .plan(&artist, at(10_000))
            .await
            .expect("the artist plans");
        let sub = subs.first().expect("the seeded album is planned");

        let found = strategy
            .search(sub, Some(BUDGET), at(10_000))
            .await
            .expect("the album search succeeds");

        let PlanOutcome::Releases(releases) = found.value else {
            panic!("the album search ends in releases");
        };
        // A release is compared by its title, link and file count: its score
        // is the matcher's.
        assert_eq!(
            vec![(
                "Pink Floyd - Animals".to_owned(),
                SLSK_BATCH_ID.to_owned(),
                Some(2),
            )],
            releases
                .into_iter()
                .map(|release| (
                    release.title,
                    release.download_url,
                    release.expected_audio_count,
                ))
                .collect::<Vec<_>>(),
            "the Soulseek folder found inside the budget is the album's one candidate",
        );
        storage.close().await;
    }

    fn build_pack_torrent(name: &str, files: &[(&[&str], u64)]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"d4:infod5:filesl");
        for (path, length) in files {
            out.extend_from_slice(format!("d6:lengthi{length}e4:pathl").as_bytes());
            for component in *path {
                out.extend_from_slice(format!("{}:{component}", component.len()).as_bytes());
            }
            out.extend_from_slice(b"ee");
        }
        out.push(b'e');
        out.extend_from_slice(format!("4:name{}:{name}", name.len()).as_bytes());
        out.extend_from_slice(b"ee");
        out
    }

    async fn mount_torrent(server: &MockServer, at_path: &str, bytes: Vec<u8>) {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, ResponseTemplate};
        Mock::given(method("GET"))
            .and(path(at_path))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/x-bittorrent")
                    .set_body_bytes(bytes),
            )
            .mount(server)
            .await;
    }

    fn pack_release(id: &str, url: &str) -> cider_search::ReleaseView {
        cider_search::ReleaseView::from_parts(cider_search::ReleaseViewParts {
            release_id: id.to_owned(),
            title: format!("Pink Floyd Discography {id}"),
            download_url: url.to_owned(),
            protocol: cider_core::ReleaseProtocol::Torrent,
            size_bytes: 1,
            seeders: Some(10),
            leechers: None,
            quality: "flac".to_owned(),
            published_at: 0,
            categories: vec![3040],
            served_by: "primary".to_owned(),
            indexers: vec!["primary".to_owned()],
            score: cider_search::ScoreView {
                total: 1,
                components: std::collections::BTreeMap::new(),
            },
            source_signals: None,
            expected_audio_count: None,
            blocklisted: false,
        })
    }

    #[tokio::test]
    async fn a_pack_grab_enqueues_only_the_wanted_files() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (_artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
        seed_download_client(&storage).await;
        let album = storage
            .albums()
            .by_id(album_id)
            .await
            .expect("by_id")
            .expect("album");
        let client = FakeDownloadClient::new();
        let routed = qbit_router(&client);
        let mut release = pack_release("packid", RELEASE_MAGNET);
        let wanted = WantedFiles::new(vec![
            "Animals/01 - Track 1.flac".to_owned(),
            "Animals/02 - Track 2.flac".to_owned(),
        ])
        .expect("the pack has files");
        release.pack_files = Some(wanted.clone());

        super::grab_for_album(
            &cider_search::SearchService::new(
                &storage,
                cider_search::AdapterCache::with_policy(permissive_egress()),
            ),
            &storage,
            &EventBus::start(BusConfig::default(), Vec::new())
                .expect("event bus")
                .0,
            routed.as_ref(),
            &album,
            &release,
            at(10_000),
        )
        .await
        .expect("pack grab ok");

        assert_eq!(
            Some(FileSelection::Only(wanted)),
            client.last_enqueued_files(),
            "the client is handed only the wanted album's file paths",
        );
        assert!(
            storage
                .grab_history()
                .has_open_grab(GrabTargetKind::Album, album_id)
                .await
                .expect("open grab"),
            "the pack grab is recorded so the import loop can claim it",
        );
        storage.close().await;
    }

    // A release no enabled client takes (a magnet, with only a Soulseek client)
    // is a no-capable-client failure, the answer the movie and TV grabs give,
    // not a bad reference.
    #[tokio::test]
    async fn a_music_grab_no_enabled_client_takes_is_no_capable_client() {
        use crate::acquire::strategy::MediaAcquisition as _;

        let TestStorage { storage, dir: _dir } = storage().await;
        let (artist_id, _album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
        let collaborators = quiet_collaborators(&storage);
        let soulseek_only = one_client(DownloadClientKind::Soulseek, &FakeDownloadClient::new());
        let strategy = super::MusicAcquisition::new(collaborators.as_ref(), &soulseek_only);
        let artist = storage
            .artists()
            .by_id(artist_id)
            .await
            .expect("the seeded artist is readable")
            .expect("the seeded artist exists");
        let subs = strategy.plan(&artist, at(10_000)).await.expect("plan");
        let sub = subs.first().expect("the album is planned");

        let err = strategy
            .record_grab(sub, &pack_release("magnet", RELEASE_MAGNET), at(10_000))
            .await
            .expect_err("no client takes a magnet");

        assert!(
            matches!(err, cider_import::ImportError::NoCapableClient { .. }),
            "got {err:?}",
        );
        storage.close().await;
    }

    // The MANUAL album picker (`search_album`) surfaces an artist-fallback
    // pack when the album-scoped search finds nothing — the same trigger the auto
    // loop uses — and flags it `pack` for the badge. The empty album query drops
    // to the artist query, whose pack is verified to contain this album.
    #[tokio::test]
    async fn search_album_surfaces_a_verified_pack_when_the_album_search_is_empty() {
        use cider_api::music_routes::port::ArtistLibrary;
        use cider_test_support::mocks::artist_fallback_newznab_mock;

        let TestStorage { storage, dir: _dir } = storage().await;
        // Seeds artist "Pink Floyd", album "Animals", tracks "Track 1"/"Track 2".
        let (artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;

        // A tracker serving a discography pack whose "Animals" folder holds the two
        // wanted tracks alongside a sibling album (so it is a strict subset).
        let tracker = MockServer::start().await;
        mount_torrent(
            &tracker,
            "/pack.torrent",
            build_pack_torrent(
                "Pink Floyd Discography",
                &[
                    (&["Animals", "01 - Track 1.flac"], 10),
                    (&["Animals", "02 - Track 2.flac"], 10),
                    (&["Meddle", "01 - Echoes.flac"], 10),
                ],
            ),
        )
        .await;
        let pack_url = format!("{}/pack.torrent", tracker.uri());

        // The album query "Pink Floyd Animals" returns nothing; the artist-level
        // fallback query "Pink Floyd" returns the FLAC pack.
        let newznab = artist_fallback_newznab_mock(
            "Pink Floyd Animals",
            "Pink Floyd",
            "Pink Floyd Discography FLAC",
            &pack_url,
        )
        .await;
        seed_indexer(&storage, "primary", &newznab).await;

        let collaborators = quiet_collaborators(&storage);
        let releases = ArtistLibrary::search_album(collaborators.as_ref(), artist_id, album_id)
            .await
            .expect("search_album")
            .releases;

        assert_eq!(
            1,
            releases.len(),
            "the verified pack is surfaced: {releases:?}"
        );
        assert!(
            releases[0].pack,
            "the surfaced pack is flagged for the badge"
        );
        assert!(
            releases[0].title.contains("Discography"),
            "the surfaced release is the discography pack: {}",
            releases[0].title,
        );
        storage.close().await;
    }

    // Release identity (music). An indexer answers the `"{artist} {album}"`
    // query with every release whose name carries the searched words: the
    // top-ranked torrent can be another album by the artist, another artist's
    // album, or a release whose files cannot hold the wanted tracklist, and the
    // album loop, search-missing and the ranked picker must keep only the album's
    // own releases. Every torrent below is an http `.torrent` served with a real
    // file list, so these tests hold both layers the identity check has — the
    // name and the file list.

    const LED_ZEPPELIN_II_TRACKS: [&str; 9] = [
        "Whole Lotta Love",
        "What Is and What Should Never Be",
        "The Lemon Song",
        "Thank You",
        "Heartbreaker",
        "Living Loving Maid (She's Just a Woman)",
        "Ramble On",
        "Moby Dick",
        "Bring It On Home",
    ];
    // A different tracklist — only the titles tell the two albums apart.
    const LED_ZEPPELIN_I_TRACKS: [&str; 9] = [
        "Good Times Bad Times",
        "Babe I'm Gonna Leave You",
        "You Shook Me",
        "Dazed and Confused",
        "Your Time Is Gonna Come",
        "Black Mountain Side",
        "Communication Breakdown",
        "I Can't Quit You Baby",
        "How Many More Times",
    ];
    const LED_ZEPPELIN_II_RELEASE: &str = "Led Zeppelin - Led Zeppelin II (1969) [FLAC]";
    const LED_ZEPPELIN_I_RELEASE: &str = "Led Zeppelin - Led Zeppelin (1969) [FLAC]";

    const QUEEN_JAZZ_TRACKS: [&str; 13] = [
        "Mustapha",
        "Fat Bottomed Girls",
        "Jealousy",
        "Bicycle Race",
        "If You Can't Beat Them",
        "Let Me Entertain You",
        "Dead on Time",
        "In Only Seven Days",
        "Dreamer's Ball",
        "Fun It",
        "Leaving Home Ain't Easy",
        "Don't Stop Me Now",
        "More of That Jazz",
    ];
    // Another artist's thirteen-track album whose release name carries both searched words, `Queen` and `Jazz`.
    const TRAVLIN_LIGHT_TRACKS: [&str; 13] = [
        "Trav'lin' Light",
        "Poetry Man",
        "I'm Gonna Live Till I Die",
        "Georgia Rose",
        "Gee Baby Ain't I Good to You",
        "Don't Cry Baby",
        "Quiet Nights of Quiet Stars (Corcovado)",
        "I Want a Little Boy",
        "Moody's Mood for Love",
        "Simply Beautiful",
        "How Long Has This Been Going On",
        "What Love Has Joined Together",
        "Hard Times",
    ];

    const GENESIS_DUKE_TRACKS: [&str; 12] = [
        "Behind the Lines",
        "Duchess",
        "Guide Vocal",
        "Man of Our Times",
        "Misunderstanding",
        "Heathaze",
        "Turn It On Again",
        "Alone Tonight",
        "Cul-de-sac",
        "Please Don't Ask",
        "Duke's Travels",
        "Duke's End",
    ];
    // The album's four singles — tracks of the album, far too few to be it.
    const DUKE_SINGLES_TRACKS: [&str; 4] = [
        "Turn It On Again",
        "Behind the Lines",
        "Misunderstanding",
        "Duchess",
    ];

    const NOTHING_ENQUEUED: Enqueued = Enqueued {
        count: 0,
        last: None,
    };

    #[tokio::test]
    async fn the_loop_grabs_the_wanted_album_when_another_album_by_the_artist_outranks_it() {
        let enqueued = loop_enqueued(
            "Led Zeppelin",
            "Led Zeppelin II",
            &LED_ZEPPELIN_II_TRACKS,
            &[
                MusicTorrent {
                    slug: "led-zeppelin-i",
                    title: LED_ZEPPELIN_I_RELEASE,
                    seeders: 150,
                    files: numbered_flacs(&LED_ZEPPELIN_I_TRACKS),
                },
                MusicTorrent {
                    slug: "led-zeppelin-ii",
                    title: LED_ZEPPELIN_II_RELEASE,
                    seeders: 5,
                    files: numbered_flacs(&LED_ZEPPELIN_II_TRACKS),
                },
            ],
        )
        .await;
        assert_eq!(
            grabbed_once("led-zeppelin-ii"),
            enqueued,
            "the wanted album's own torrent is grabbed, not the artist's other album ranked above it",
        );
    }

    #[tokio::test]
    async fn the_loop_does_not_grab_another_album_by_the_artist() {
        let enqueued = loop_enqueued(
            "Led Zeppelin",
            "Led Zeppelin II",
            &LED_ZEPPELIN_II_TRACKS,
            &[MusicTorrent {
                slug: "led-zeppelin-i",
                title: LED_ZEPPELIN_I_RELEASE,
                seeders: 150,
                files: numbered_flacs(&LED_ZEPPELIN_I_TRACKS),
            }],
        )
        .await;
        assert_eq!(
            NOTHING_ENQUEUED, enqueued,
            "another album by the artist must not be grabbed for Led Zeppelin II",
        );
    }

    #[tokio::test]
    async fn the_loop_does_not_grab_another_artists_album_sharing_the_searched_words() {
        let enqueued = loop_enqueued(
            "Queen",
            "Jazz",
            &QUEEN_JAZZ_TRACKS,
            &[MusicTorrent {
                slug: "travlin-light",
                title: "Queen Latifah - Trav'lin' Light (2007) [Jazz] [FLAC]",
                seeders: 150,
                files: numbered_flacs(&TRAVLIN_LIGHT_TRACKS),
            }],
        )
        .await;
        assert_eq!(
            NOTHING_ENQUEUED, enqueued,
            "another artist's album must not be grabbed for Queen - Jazz",
        );
    }

    #[tokio::test]
    async fn the_loop_does_not_grab_a_torrent_too_small_to_hold_the_album_even_when_its_name_matches()
     {
        let enqueued = loop_enqueued(
            "Genesis",
            "Duke",
            &GENESIS_DUKE_TRACKS,
            &[MusicTorrent {
                slug: "duke-singles",
                title: "Genesis - Duke (1980) [FLAC]",
                seeders: 150,
                files: numbered_flacs(&DUKE_SINGLES_TRACKS),
            }],
        )
        .await;
        assert_eq!(
            NOTHING_ENQUEUED, enqueued,
            "a four-file torrent cannot be the twelve-track album, whatever its name says",
        );
    }

    #[tokio::test]
    async fn search_missing_grabs_the_wanted_album_when_another_album_by_the_artist_outranks_it() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (artist_id, _album_id, _track_ids) = seed_album_with_titles(
            &storage,
            "Led Zeppelin",
            "Led Zeppelin II",
            &owned_titles(&LED_ZEPPELIN_II_TRACKS),
            Some(at(100)),
        )
        .await;
        seed_download_client(&storage).await;
        let fixture = serve_music_torrents(&[
            MusicTorrent {
                slug: "led-zeppelin-i",
                title: LED_ZEPPELIN_I_RELEASE,
                seeders: 150,
                files: numbered_flacs(&LED_ZEPPELIN_I_TRACKS),
            },
            MusicTorrent {
                slug: "led-zeppelin-ii",
                title: LED_ZEPPELIN_II_RELEASE,
                seeders: 5,
                files: numbered_flacs(&LED_ZEPPELIN_II_TRACKS),
            },
        ])
        .await;
        seed_indexer(&storage, "primary", &fixture.indexer).await;
        let collaborators = quiet_collaborators(&storage);
        let client = FakeDownloadClient::new();
        let artist = storage
            .artists()
            .by_id(artist_id)
            .await
            .expect("the seeded artist is readable")
            .expect("the seeded artist exists");

        let routed = qbit_router(&client);
        let _summary =
            super::search_artist_missing_now(collaborators.as_ref(), &routed, &artist, at(10_000))
                .await;

        assert_eq!(
            grabbed_once("led-zeppelin-ii"),
            enqueued_slugs(&client, &fixture.tracker),
            "search-missing grabs the wanted album's own torrent, not the artist's other album ranked above it",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn the_picker_does_not_offer_another_album_by_the_artist() {
        use cider_api::music_routes::port::ArtistLibrary;

        let TestStorage { storage, dir: _dir } = storage().await;
        let (artist_id, album_id, _track_ids) = seed_album_with_titles(
            &storage,
            "Led Zeppelin",
            "Led Zeppelin II",
            &owned_titles(&LED_ZEPPELIN_II_TRACKS),
            Some(at(100)),
        )
        .await;
        let fixture = serve_music_torrents(&[
            MusicTorrent {
                slug: "led-zeppelin-i",
                title: LED_ZEPPELIN_I_RELEASE,
                seeders: 150,
                files: numbered_flacs(&LED_ZEPPELIN_I_TRACKS),
            },
            MusicTorrent {
                slug: "led-zeppelin-ii",
                title: LED_ZEPPELIN_II_RELEASE,
                seeders: 5,
                files: numbered_flacs(&LED_ZEPPELIN_II_TRACKS),
            },
        ])
        .await;
        seed_indexer(&storage, "primary", &fixture.indexer).await;
        let collaborators = quiet_collaborators(&storage);

        let offered: Vec<String> =
            ArtistLibrary::search_album(collaborators.as_ref(), artist_id, album_id)
                .await
                .expect("the picker search succeeds")
                .releases
                .into_iter()
                .map(|release| release.title)
                .collect();

        assert_eq!(
            vec![LED_ZEPPELIN_II_RELEASE.to_owned()],
            offered,
            "the picker offers only the wanted album's torrent, not the artist's other album",
        );
        storage.close().await;
    }

    async fn seed_led_zeppelin_ii_with_an_optional_bonus(
        storage: &Storage,
    ) -> (i64, i64, MusicFixture) {
        let mut titles = owned_titles(&LED_ZEPPELIN_II_TRACKS);
        titles.push("La La".to_owned());
        let (artist_id, album_id, track_ids) = seed_album_with_titles(
            storage,
            "Led Zeppelin",
            "Led Zeppelin II",
            &titles,
            Some(at(100)),
        )
        .await;
        storage
            .tracks()
            .mark_edition_extras(
                album_id,
                &track_ids[LED_ZEPPELIN_II_TRACKS.len()..],
                at(200),
            )
            .await
            .expect("the bonus track is marked optional");
        let fixture = serve_music_torrents(&[MusicTorrent {
            slug: "led-zeppelin-ii",
            title: LED_ZEPPELIN_II_RELEASE,
            seeders: 5,
            files: numbered_flacs(&LED_ZEPPELIN_II_TRACKS),
        }])
        .await;
        seed_indexer(storage, "primary", &fixture.indexer).await;
        (artist_id, album_id, fixture)
    }

    #[tokio::test]
    async fn the_loop_grabs_the_standard_edition_of_an_album_whose_bonus_track_is_optional() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (_artist_id, _album_id, fixture) =
            seed_led_zeppelin_ii_with_an_optional_bonus(&storage).await;
        seed_download_client(&storage).await;
        let collaborators = quiet_collaborators(&storage);
        let client = FakeDownloadClient::new();

        let routed = qbit_router(&client);
        let _metrics =
            music_search_once(&collaborators, &routed, no_throttle(), || at(10_000)).await;

        assert_eq!(
            grabbed_once("led-zeppelin-ii"),
            enqueued_slugs(&client, &fixture.tracker),
            "a torrent holding the standard edition holds every wanted track: the optional \
             bonus is not looked for",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn the_picker_offers_the_standard_edition_of_an_album_whose_bonus_track_is_optional() {
        use cider_api::music_routes::port::ArtistLibrary;

        let TestStorage { storage, dir: _dir } = storage().await;
        let (artist_id, album_id, _fixture) =
            seed_led_zeppelin_ii_with_an_optional_bonus(&storage).await;
        let collaborators = quiet_collaborators(&storage);

        let offered: Vec<String> =
            ArtistLibrary::search_album(collaborators.as_ref(), artist_id, album_id)
                .await
                .expect("the picker search succeeds")
                .releases
                .into_iter()
                .map(|release| release.title)
                .collect();

        assert_eq!(
            vec![LED_ZEPPELIN_II_RELEASE.to_owned()],
            offered,
            "the picker offers the standard edition's torrent: the optional bonus is not \
             looked for",
        );
        storage.close().await;
    }

    // The picker's torrent fan-out can take most of the router's request window,
    // so the file-list check gets only what the picker's budget has left:
    // a tracker slow to serve its `.torrent` cannot hold the request past the
    // budget. The picker is manual, so the release it could not check in time is
    // still offered; only the one its file list proves too small is not.
    #[tokio::test]
    async fn a_slow_tracker_cannot_push_the_picker_past_its_budget() {
        use std::time::Duration;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, ResponseTemplate};

        const BUDGET: Duration = Duration::from_secs(2);
        const STALL: Duration = Duration::from_secs(10);
        const VERIFIED: &str = "Queen - Jazz (1978) [FLAC]";
        const UNCHECKED: &str = "Queen - Jazz (2011 Remaster) [FLAC]";
        let TestStorage { storage, dir: _dir } = storage().await;
        let (artist_id, album_id, _track_ids) = seed_album_with_titles(
            &storage,
            "Queen",
            "Jazz",
            &owned_titles(&QUEEN_JAZZ_TRACKS),
            Some(at(100)),
        )
        .await;
        let fixture = serve_music_torrents(&[
            MusicTorrent {
                slug: "queen-jazz",
                title: VERIFIED,
                seeders: 150,
                files: numbered_flacs(&QUEEN_JAZZ_TRACKS),
            },
            MusicTorrent {
                slug: "queen-jazz-singles",
                title: "Queen - Jazz (2011) [FLAC]",
                seeders: 40,
                files: numbered_flacs(&QUEEN_JAZZ_TRACKS[..4]),
            },
            MusicTorrent {
                slug: "queen-jazz-stalled",
                title: UNCHECKED,
                seeders: 5,
                files: numbered_flacs(&QUEEN_JAZZ_TRACKS),
            },
        ])
        .await;
        // The lowest-ranked release's tracker answers long after the budget: a
        // higher-priority mock over the same path holds its `.torrent` back.
        Mock::given(method("GET"))
            .and(path("/queen-jazz-stalled.torrent"))
            .respond_with(ResponseTemplate::new(200).set_delay(STALL))
            .with_priority(1)
            .mount(&fixture.tracker)
            .await;
        seed_indexer(&storage, "primary", &fixture.indexer).await;
        let collaborators = quiet_collaborators(&storage);

        let started = std::time::Instant::now();
        let offered: Vec<String> = collaborators
            .search_album_within(artist_id, album_id, BUDGET)
            .await
            .expect("the picker search succeeds")
            .releases
            .into_iter()
            .map(|release| release.title)
            .collect();
        let elapsed = started.elapsed();

        assert_eq!(
            vec![VERIFIED.to_owned(), UNCHECKED.to_owned()],
            offered,
            "the verified and the unchecked release are offered; the too-small one is not",
        );
        assert!(
            elapsed < Duration::from_secs(6),
            "the picker answers within its {BUDGET:?} budget, not after the {STALL:?} stall: took {elapsed:?}",
        );
        storage.close().await;
    }

    const ANIMALS_QUERY: &str = "Pink Floyd Animals";
    const PINK_FLOYD_QUERY: &str = "Pink Floyd";

    // The artist search cuts every indexer at its budget and waits a grace past
    // it, so an indexer still running then is reported as timed out, never lost
    // with the album query the budget would otherwise drop.
    #[tokio::test]
    async fn the_artist_search_reports_an_indexer_its_budget_cut_as_timed_out() {
        use std::time::Duration;

        use cider_search::IndexerFailureView;
        use wiremock::Mock;
        use wiremock::matchers::{method, path};

        use crate::search_budget::test::{freeze_clock, stalled_feed, step_once_asked};

        const BUDGET: Duration = Duration::from_secs(1);
        let TestStorage { storage, dir: _dir } = storage().await;
        let (artist_id, _album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
        let (feed, mut asks) = stalled_feed();
        let slow = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .respond_with(feed)
            .mount(&slow)
            .await;
        seed_indexer(&storage, "slow", &slow).await;
        let collaborators = quiet_collaborators(&storage);

        let _frozen = freeze_clock();
        let found = step_once_asked(
            collaborators.search_artist_ranked(artist_id, BUDGET),
            &mut asks,
            1,
            BUDGET + Duration::from_millis(1),
        )
        .await
        .expect("the artist search succeeds");

        assert_eq!(
            vec![IndexerFailureView {
                indexer: "slow".to_owned(),
                reason: "deadline has elapsed".to_owned(),
            }],
            found.failures,
            "the indexer the budget cut is reported as timed out",
        );
        storage.close().await;
    }

    // The album picker's pack fallback cuts every indexer at what is left of the
    // budget, so an indexer still running then is reported as timed out, never
    // lost with the fallback the budget would otherwise abandon. The budget is
    // counted on the real clock, so it stays below the grace: the one step past
    // it reaches the cut and never the abandonment, however long the album's
    // own search took.
    #[tokio::test]
    async fn the_pack_fallback_reports_an_indexer_its_budget_cut_as_timed_out() {
        use std::time::Duration;

        use cider_search::IndexerFailureView;
        use wiremock::Mock;
        use wiremock::matchers::{method, path, query_param};

        use crate::search_budget::BUDGET_GRACE;
        use crate::search_budget::test::{freeze_clock, stalled_feed, step_once_asked};

        const BUDGET: Duration = Duration::from_millis(500);
        assert!(
            BUDGET + Duration::from_millis(1) < BUDGET_GRACE,
            "the step past the budget stays inside the grace",
        );
        let TestStorage { storage, dir: _dir } = storage().await;
        let (artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
        let fixture = serve_music_answers(&[(Some(ANIMALS_QUERY), &[])]).await;
        let (feed, mut asks) = stalled_feed();
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("q", PINK_FLOYD_QUERY))
            .respond_with(feed)
            .mount(&fixture.indexer)
            .await;
        seed_indexer(&storage, "primary", &fixture.indexer).await;
        let collaborators = quiet_collaborators(&storage);

        let _frozen = freeze_clock();
        let found = step_once_asked(
            collaborators.search_album_within(artist_id, album_id, BUDGET),
            &mut asks,
            1,
            BUDGET + Duration::from_millis(1),
        )
        .await
        .expect("the picker search succeeds");

        assert_eq!(
            (
                0,
                vec![IndexerFailureView {
                    indexer: "primary".to_owned(),
                    reason: "deadline has elapsed".to_owned(),
                }],
            ),
            (found.releases.len(), found.failures),
            "the album search found nothing, and the fallback's indexer cut at the budget is \
             reported as timed out",
        );
        storage.close().await;
    }

    // The album picker's pack fallback never starts once the budget is spent:
    // its artist search would dial every indexer only to report each one as
    // timed out, the ones that answered the album search included.
    #[tokio::test]
    async fn the_album_picker_starts_no_pack_fallback_once_its_budget_is_spent() {
        use std::time::Duration;

        use crate::search_budget::test::freeze_clock;

        let TestStorage { storage, dir: _dir } = storage().await;
        let (artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
        let fixture = serve_music_answers(&[(Some(ANIMALS_QUERY), &[])]).await;
        seed_indexer(&storage, "primary", &fixture.indexer).await;
        let collaborators = quiet_collaborators(&storage);

        // A frozen clock never fires a zero deadline, so a fallback that starts
        // is seen asking its indexer for the artist.
        let _frozen = freeze_clock();
        let found = collaborators
            .search_album_within(artist_id, album_id, Duration::ZERO)
            .await
            .expect("the picker search succeeds");
        let artist_searches = fixture
            .indexer
            .received_requests()
            .await
            .expect("the indexer records its requests")
            .iter()
            .filter(|request| {
                request
                    .url
                    .query_pairs()
                    .any(|(name, value)| name == "q" && value == PINK_FLOYD_QUERY)
            })
            .count();

        assert_eq!(
            (0, Vec::new(), 0),
            (found.releases.len(), found.failures, artist_searches),
            "a spent budget finds nothing, names no indexer and never asks for the artist",
        );
        storage.close().await;
    }

    fn other_pink_floyd_releases() -> [MusicTorrent<'static>; 2] {
        [
            MusicTorrent {
                slug: "meddle",
                title: "Pink Floyd - Meddle (1971) [FLAC]",
                seeders: 150,
                files: numbered_flacs(&["Echoes"]),
            },
            MusicTorrent {
                slug: "animals-live",
                title: "Pink Floyd - Animals (Live In Oakland 1977) [FLAC]",
                seeders: 90,
                files: numbered_flacs(&["Track 1", "Track 2"]),
            },
        ]
    }

    fn pink_floyd_discography() -> MusicTorrent<'static> {
        MusicTorrent {
            slug: "discography",
            title: "Pink Floyd - Discography (1967-2014) [FLAC]",
            seeders: 80,
            files: vec![
                "Animals/01 - Track 1.flac".to_owned(),
                "Animals/02 - Track 2.flac".to_owned(),
                "Meddle/01 - Echoes.flac".to_owned(),
            ],
        }
    }

    // The album check runs before the empty test, so a search whose every
    // release is another album still reaches the artist-pack fallback: the pack
    // holding the album is grabbed, only its files downloading.
    #[tokio::test]
    async fn the_loop_falls_back_to_the_artist_pack_when_every_album_release_is_another_album() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let _seeded = seed_artist_album_tracks(&storage, 2).await;
        seed_download_client(&storage).await;
        let fixture = serve_music_answers(&[
            (Some(ANIMALS_QUERY), &other_pink_floyd_releases()),
            (Some(PINK_FLOYD_QUERY), &[pink_floyd_discography()]),
        ])
        .await;
        seed_indexer(&storage, "primary", &fixture.indexer).await;
        let collaborators = quiet_collaborators(&storage);
        let client = FakeDownloadClient::new();

        let routed = qbit_router(&client);
        let _metrics =
            music_search_once(&collaborators, &routed, no_throttle(), || at(10_000)).await;

        assert_eq!(
            grabbed_once("discography"),
            enqueued_slugs(&client, &fixture.tracker),
            "the artist pack holding the album is grabbed once every album release is refused",
        );
        assert_eq!(
            Some(FileSelection::Only(
                WantedFiles::new(vec![
                    "Animals/01 - Track 1.flac".to_owned(),
                    "Animals/02 - Track 2.flac".to_owned(),
                ])
                .expect("the album has files"),
            )),
            client.last_enqueued_files(),
            "the pack is enqueued with only the album's files",
        );
        storage.close().await;
    }

    const LISTED_HASH: &str = "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef";

    // One link: the search's file-list check gets a `.torrent`, the grab's fetch
    // a redirect to a magnet.
    async fn serve_a_torrent_then_a_magnet(tracker: &MockServer, at_path: &str, bytes: Vec<u8>) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, Request, ResponseTemplate};

        let fetches = AtomicUsize::new(0);
        Mock::given(method("GET"))
            .and(path(at_path))
            .respond_with(move |_request: &Request| {
                if fetches.fetch_add(1, Ordering::SeqCst).is_multiple_of(2) {
                    ResponseTemplate::new(200)
                        .insert_header("content-type", "application/x-bittorrent")
                        .set_body_bytes(bytes.clone())
                } else {
                    ResponseTemplate::new(301).insert_header(
                        "location",
                        format!("magnet:?xt=urn:btih:{LISTED_HASH}").as_str(),
                    )
                }
            })
            .with_priority(1)
            .mount(tracker)
            .await;
    }

    // A qBittorrent holding the magnet's torrent for another grab, which no
    // request may change.
    async fn qbit_listing_the_magnet() -> MockServer {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, ResponseTemplate};

        let qbit = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                    "hash": LISTED_HASH, "name": "Pink Floyd Discography", "category": "cider",
                    "progress": 0.5_f32, "state": "downloading", "size": 1000_u64,
                    "downloaded": 500_u64, "dlspeed": 0_u64, "eta": -1_i64, "save_path": "/dl",
                    "content_path": "/dl/Pink Floyd Discography"
                }])),
            )
            .mount(&qbit)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/files"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                { "name": "Discography/Animals/01 - Track 1.flac" },
                { "name": "Discography/Animals/02 - Track 2.flac" },
                { "name": "Discography/Meddle/01 - Echoes.flac" },
            ])))
            .mount(&qbit)
            .await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
            .expect(0)
            .mount(&qbit)
            .await;
        qbit
    }

    #[tokio::test]
    async fn a_pack_whose_link_turns_into_a_listed_magnet_is_refused_and_blocklisted() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let _seeded = seed_artist_album_tracks(&storage, 2).await;
        let pack = pink_floyd_discography();
        let fixture = serve_music_answers(&[
            (Some(ANIMALS_QUERY), &other_pink_floyd_releases()),
            (Some(PINK_FLOYD_QUERY), &[pink_floyd_discography()]),
        ])
        .await;
        serve_a_torrent_then_a_magnet(
            &fixture.tracker,
            "/discography.torrent",
            build_pack_torrent(
                pack.title,
                &[
                    (&["Animals", "01 - Track 1.flac"], 10),
                    (&["Animals", "02 - Track 2.flac"], 10),
                    (&["Meddle", "01 - Echoes.flac"], 10),
                ],
            ),
        )
        .await;
        seed_indexer(&storage, "primary", &fixture.indexer).await;
        let qbit = qbit_listing_the_magnet().await;
        seed_client(&storage, DownloadClientKind::Qbittorrent, &qbit.uri()).await;
        let collaborators = quiet_collaborators(&storage);

        let first = music_search_once(
            &collaborators,
            &stored_clients(&storage),
            no_throttle(),
            || at(10_000),
        )
        .await;
        let after_first = blocklisted_titles(&storage).await;
        // Five hours on, past the 4 h backoff the first refusal started.
        let second = music_search_once(
            &collaborators,
            &stored_clients(&storage),
            no_throttle(),
            || at(28_000),
        )
        .await;
        let changes: Vec<String> = qbit
            .received_requests()
            .await
            .expect("the mock server records requests")
            .iter()
            .filter(|request| request.method.as_str() == "POST")
            .map(|request| request.url.path().to_owned())
            .collect();

        assert_eq!(
            (
                (0, 1),
                Vec::new(),
                (0, 1),
                vec![Some(pack.title.to_owned())],
                Vec::<String>::new(),
            ),
            (
                (first.grabbed, first.errored),
                after_first,
                (second.grabbed, second.errored),
                blocklisted_titles(&storage).await,
                changes,
            ),
            "each grab is refused, the second refusal blocklists the copy, and the listed \
             torrent is never restricted, started or removed",
        );
        storage.close().await;
    }

    // A pack the running matcher already judged for the album is passed over
    // before the pack check too, so the next pack holding the album is checked
    // and grabbed rather than the fallback ending on the judged one.
    #[tokio::test]
    async fn a_judged_top_pack_does_not_hide_the_next_pack() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (_artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
        seed_download_client(&storage).await;
        let boxset = MusicTorrent {
            slug: "boxset",
            title: "Pink Floyd - The Studio Albums Box Set [FLAC]",
            seeders: 60,
            ..pink_floyd_discography()
        };
        let fixture = serve_music_answers(&[
            (Some(ANIMALS_QUERY), &other_pink_floyd_releases()),
            (Some(PINK_FLOYD_QUERY), &[pink_floyd_discography(), boxset]),
        ])
        .await;
        seed_indexer(&storage, "primary", &fixture.indexer).await;
        let collaborators = quiet_collaborators(&storage);
        let client = FakeDownloadClient::new();
        let routed = qbit_router(&client);
        let repo = storage.grab_history();

        let _first = music_search_once(&collaborators, &routed, no_throttle(), || at(10_000)).await;
        let first = enqueued_slugs(&client, &fixture.tracker);
        let grab = repo
            .list()
            .await
            .expect("grabs")
            .pop()
            .expect("the first tick's grab");
        repo.mark_status(grab.id, GrabStatus::Imported, 1_000)
            .await
            .expect("imported");
        repo.stamp_matcher_version(
            grab.download_client,
            &grab.external_id.clone().expect("handle"),
            album_id,
            MatcherVersion::new(cider_import::MATCHER_VERSION),
        )
        .await
        .expect("stamp");
        let _second =
            music_search_once(&collaborators, &routed, no_throttle(), || at(20_000)).await;
        let second = enqueued_slugs(&client, &fixture.tracker);

        assert_eq!(
            (grabbed_once("discography"), 2, Some("boxset".to_owned())),
            (first, second.count, second.last),
            "the second tick grabs the pack the judged one ranked above",
        );
        storage.close().await;
    }

    // The picker's fallback likewise still runs when the album query
    // answered with nothing but other releases, and offers the pack flagged.
    #[tokio::test]
    async fn the_picker_falls_back_to_the_artist_pack_when_every_album_release_is_another_album() {
        use cider_api::music_routes::port::ArtistLibrary;

        let TestStorage { storage, dir: _dir } = storage().await;
        let (artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
        let fixture = serve_music_answers(&[
            (Some(ANIMALS_QUERY), &other_pink_floyd_releases()),
            (Some(PINK_FLOYD_QUERY), &[pink_floyd_discography()]),
        ])
        .await;
        seed_indexer(&storage, "primary", &fixture.indexer).await;
        let collaborators = quiet_collaborators(&storage);

        let offered: Vec<(String, bool)> =
            ArtistLibrary::search_album(collaborators.as_ref(), artist_id, album_id)
                .await
                .expect("the picker search succeeds")
                .releases
                .into_iter()
                .map(|release| (release.title, release.pack))
                .collect();

        assert_eq!(
            vec![(pink_floyd_discography().title.to_owned(), true)],
            offered,
            "only the verified pack is offered, flagged as one",
        );
        storage.close().await;
    }

    // An album with no tracklist yet has nothing to check a file list against,
    // so the picker judges its releases by name alone: the correctly named one
    // is offered whatever its files hold, without a fetch, and another album's
    // release is not offered.
    #[tokio::test]
    async fn the_picker_judges_a_track_less_albums_releases_by_name_alone() {
        use cider_api::music_routes::port::ArtistLibrary;

        let TestStorage { storage, dir: _dir } = storage().await;
        let (artist_id, album_id, _track_ids) =
            seed_album_with_titles(&storage, "Pink Floyd", "Animals", &[], Some(at(100))).await;
        let fixture = serve_music_torrents(&[
            MusicTorrent {
                slug: "animals",
                title: RELEASE_TITLE,
                seeders: 80,
                files: numbered_flacs(&["Pigs"]),
            },
            MusicTorrent {
                slug: "meddle",
                title: "Pink Floyd - Meddle (1971) [FLAC]",
                seeders: 150,
                files: numbered_flacs(&["Echoes"]),
            },
        ])
        .await;
        seed_indexer(&storage, "primary", &fixture.indexer).await;
        let collaborators = quiet_collaborators(&storage);

        let offered: Vec<String> =
            ArtistLibrary::search_album(collaborators.as_ref(), artist_id, album_id)
                .await
                .expect("the picker search succeeds")
                .releases
                .into_iter()
                .map(|release| release.title)
                .collect();

        assert_eq!(
            vec![RELEASE_TITLE.to_owned()],
            offered,
            "the release named for the album is offered and the other album's is not",
        );
        let fetched = fixture
            .tracker
            .received_requests()
            .await
            .expect("the tracker mock records its requests");
        assert!(
            fetched.is_empty(),
            "no .torrent is fetched without a tracklist to check it against: {fetched:?}",
        );
        storage.close().await;
    }

    async fn serve_empty_searches(
        album_delay: std::time::Duration,
        artist_delay: std::time::Duration,
    ) -> MockServer {
        use wiremock::matchers::{method, path, query_param};
        use wiremock::{Mock, ResponseTemplate};

        let indexer = MockServer::start().await;
        for (query, delay) in [
            ("Pink Floyd Animals", album_delay),
            ("Pink Floyd", artist_delay),
        ] {
            Mock::given(method("GET"))
                .and(path("/api"))
                .and(query_param("t", "search"))
                .and(query_param("q", query))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_string(EMPTY_FEED)
                        .set_delay(delay),
                )
                .mount(&indexer)
                .await;
        }
        indexer
    }

    // The picker's artist-pack fallback is another torrent fan-out, which
    // alone can take most of the router's request window: it runs only in
    // what the picker's budget has left and is abandoned when that runs out.
    #[tokio::test]
    async fn the_picker_abandons_the_artist_pack_fallback_at_its_budget() {
        use std::time::Duration;
        const BUDGET: Duration = Duration::from_secs(2);
        const STALL: Duration = Duration::from_secs(10);
        let TestStorage { storage, dir: _dir } = storage().await;
        let (artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
        let indexer = serve_empty_searches(Duration::ZERO, STALL).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let collaborators = quiet_collaborators(&storage);

        let started = std::time::Instant::now();
        let offered = collaborators
            .search_album_within(artist_id, album_id, BUDGET)
            .await
            .expect("the picker search succeeds")
            .releases;
        let elapsed = started.elapsed();

        assert!(
            offered.is_empty(),
            "nothing is offered once the fallback is abandoned: {offered:?}"
        );
        assert!(
            elapsed < Duration::from_secs(6),
            "the picker answers at its {BUDGET:?} budget, not after the fallback's {STALL:?} search: took {elapsed:?}",
        );
        storage.close().await;
    }

    struct PackBehindLogin {
        _indexer: MockServer,
        tracker: MockServer,
        tracker_id: i64,
    }

    impl PackBehindLogin {
        async fn served_the_pack_download(&self) -> bool {
            self.tracker
                .received_requests()
                .await
                .expect("the tracker records its requests")
                .iter()
                .any(|request| request.url.path() == "/forum/dl.php")
        }
    }

    // The tracker is addressed as `localhost`, a host no other seeded indexer shares, so the pack check fetches through the tracker's session.
    async fn serve_a_pack_behind_a_stalling_login(
        storage: &Storage,
        stall: std::time::Duration,
    ) -> PackBehindLogin {
        use wiremock::matchers::{method, path, query_param};
        use wiremock::{Mock, ResponseTemplate};

        let tracker = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/forum/login.php"))
            .respond_with(
                ResponseTemplate::new(302)
                    .append_header("location", "/forum/index.php")
                    .append_header("set-cookie", "bb_session=fresh; Path=/; HttpOnly")
                    .append_header("set-cookie", "bb_ssl=1; Path=/"),
            )
            .mount(&tracker)
            .await;
        Mock::given(method("GET"))
            .and(path("/forum/dl.php"))
            .respond_with(ResponseTemplate::new(200).set_delay(stall))
            .mount(&tracker)
            .await;
        let tracker_url = format!("http://localhost:{}", tracker.address().port());
        let tracker_id = storage
            .indexers()
            .create(&NewIndexer {
                auth: IndexerAuth::FormLogin(cider_core::FormLoginCredential::new(
                    "alice".to_owned(),
                    "hunter2".to_owned(),
                )),
                ..test_util::new_indexer(
                    "rut",
                    TrackerKind::Rutracker,
                    &format!("{tracker_url}/"),
                    &[2040],
                )
            })
            .await
            .expect("create the form-login tracker")
            .id;
        let pack = format!(
            r#"<item>
                <title>{title}</title>
                <enclosure url="{tracker_url}/forum/dl.php?t=1" length="400000000" type="application/x-bittorrent"/>
                <pubDate>Mon, 01 Jan 2024 00:00:00 +0000</pubDate>
                <torznab:attr name="seeders" value="80"/>
                <torznab:attr name="category" value="3040"/>
            </item>"#,
            title = pink_floyd_discography().title,
        );
        let indexer = MockServer::start().await;
        for (query, items) in [(ANIMALS_QUERY, ""), (PINK_FLOYD_QUERY, pack.as_str())] {
            Mock::given(method("GET"))
                .and(path("/api"))
                .and(query_param("t", "search"))
                .and(query_param("q", query))
                .respond_with(ResponseTemplate::new(200).set_body_string(format!(
                    r#"<?xml version="1.0"?><rss><channel>{items}</channel></rss>"#
                )))
                .mount(&indexer)
                .await;
        }
        seed_indexer(storage, "primary", &indexer).await;
        PackBehindLogin {
            _indexer: indexer,
            tracker,
            tracker_id,
        }
    }

    async fn has_saved_session(storage: &Storage, tracker_id: i64) -> bool {
        storage
            .tracker_sessions()
            .get(tracker_id)
            .await
            .expect("the session read succeeds")
            .is_some()
    }

    // The picker's pack check runs in what its budget has left and stops
    // its own fetches there instead of being cut off from outside, so a tracker
    // session it logged in with is saved even when the budget runs out — the
    // next fetch reuses it rather than logging in again.
    #[tokio::test]
    async fn the_picker_saves_the_session_its_pack_check_logged_in_with_at_its_budget() {
        use std::time::Duration;
        const BUDGET: Duration = Duration::from_secs(5);
        const STALL: Duration = Duration::from_secs(30);
        let TestStorage { storage, dir: _dir } = storage().await;
        let (artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
        let fixture = serve_a_pack_behind_a_stalling_login(&storage, STALL).await;
        let collaborators = quiet_collaborators(&storage);

        let started = std::time::Instant::now();
        let offered = collaborators
            .search_album_within(artist_id, album_id, BUDGET)
            .await
            .expect("the picker search succeeds")
            .releases;
        let elapsed = started.elapsed();

        assert!(
            offered.is_empty(),
            "a pack whose file list never arrived is not offered: {offered:?}"
        );
        assert!(
            elapsed < Duration::from_secs(9),
            "the picker answers at its {BUDGET:?} budget, not after the {STALL:?} stall: took {elapsed:?}",
        );
        assert!(
            fixture.served_the_pack_download().await,
            "the pack check logged in and was fetching the pack when the {BUDGET:?} budget ran out; \
             a host too loaded to reach the login inside the budget fails here",
        );
        assert!(
            has_saved_session(&storage, fixture.tracker_id).await,
            "the session the pack check logged in with is saved",
        );
        storage.close().await;
    }

    // Search-missing's pack check likewise stops at the album's budget and
    // still saves the session it logged in with.
    #[tokio::test]
    async fn the_search_missing_fallback_saves_the_session_its_pack_check_logged_in_with() {
        use std::time::Duration;

        use crate::acquire::strategy::MediaAcquisition as _;

        const BUDGET: Duration = Duration::from_secs(5);
        const STALL: Duration = Duration::from_secs(30);
        let TestStorage { storage, dir: _dir } = storage().await;
        let (artist_id, _album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
        let fixture = serve_a_pack_behind_a_stalling_login(&storage, STALL).await;
        let collaborators = quiet_collaborators(&storage);
        let strategy = super::MusicAcquisition::new(collaborators.as_ref(), &no_clients());
        let artist = storage
            .artists()
            .by_id(artist_id)
            .await
            .expect("the seeded artist is readable")
            .expect("the seeded artist exists");
        let subs = strategy
            .plan(&artist, at(10_000))
            .await
            .expect("the artist plans");
        let sub = subs.first().expect("the seeded album is planned");

        let started = std::time::Instant::now();
        let found = strategy
            .search(sub, Some(BUDGET), at(10_000))
            .await
            .expect("the album search succeeds");
        let elapsed = started.elapsed();

        assert!(
            matches!(&found.value, PlanOutcome::Releases(releases) if releases.is_empty()),
            "a pack whose file list never arrived is not a candidate",
        );
        assert!(
            elapsed < Duration::from_secs(9),
            "the album's search ends at its {BUDGET:?} budget, not after the {STALL:?} stall: took {elapsed:?}",
        );
        assert!(
            fixture.served_the_pack_download().await,
            "the pack check logged in and was fetching the pack when the {BUDGET:?} budget ran out; \
             a host too loaded to reach the login inside the budget fails here",
        );
        assert!(
            has_saved_session(&storage, fixture.tracker_id).await,
            "the session the pack check logged in with is saved",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn the_search_missing_budget_bounds_every_leg_after_the_torrent_search() {
        use std::time::Duration;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, ResponseTemplate};

        use crate::acquire::strategy::MediaAcquisition as _;

        const BUDGET: Duration = Duration::from_secs(3);
        const TORRENT_SEARCH: Duration = Duration::from_millis(2500);
        const STALL: Duration = Duration::from_secs(10);
        // A leg escaping the budget adds its whole STALL past TORRENT_SEARCH;
        // this much slack over the budget still catches that on a loaded runner.
        const SLACK: Duration = Duration::from_secs(5);
        let TestStorage { storage, dir: _dir } = storage().await;
        let (artist_id, _album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
        let indexer = serve_empty_searches(TORRENT_SEARCH, STALL).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let slskd = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v0/searches"))
            .respond_with(ResponseTemplate::new(201).set_delay(STALL))
            .mount(&slskd)
            .await;
        seed_soulseek_indexer(&storage, &slskd).await;
        let collaborators = quiet_collaborators(&storage);
        let strategy = super::MusicAcquisition::new(collaborators.as_ref(), &no_clients());
        let artist = storage
            .artists()
            .by_id(artist_id)
            .await
            .expect("the seeded artist is readable")
            .expect("the seeded artist exists");
        let subs = strategy
            .plan(&artist, at(10_000))
            .await
            .expect("the artist plans");
        let sub = subs.first().expect("the seeded album is planned");

        let started = std::time::Instant::now();
        let found = strategy
            .search(sub, Some(BUDGET), at(10_000))
            .await
            .expect("the album search succeeds");
        let elapsed = started.elapsed();

        assert!(
            matches!(&found.value, PlanOutcome::Releases(releases) if releases.is_empty()),
            "nothing is found inside the budget",
        );
        assert!(
            elapsed < BUDGET + SLACK,
            "the album's search ends near its {BUDGET:?} budget, not after a {STALL:?} leg: took {elapsed:?}",
        );
        storage.close().await;
    }

    // Search-missing hands a late album only what the albums before it left, so
    // the torrent search itself — otherwise bounded only by the per-indexer
    // clamp — runs in that, each indexer cut when it runs out.
    #[tokio::test]
    async fn the_search_missing_budget_bounds_the_torrent_search() {
        use std::time::Duration;

        use crate::acquire::strategy::MediaAcquisition as _;

        const BUDGET: Duration = Duration::from_secs(1);
        const STALL: Duration = Duration::from_secs(10);
        // A torrent search escaping the budget adds its whole STALL; this much
        // slack over the budget still catches that on a loaded runner.
        const SLACK: Duration = Duration::from_secs(5);
        let TestStorage { storage, dir: _dir } = storage().await;
        let (artist_id, _album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
        let indexer = serve_empty_searches(STALL, Duration::ZERO).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let collaborators = quiet_collaborators(&storage);
        let strategy = super::MusicAcquisition::new(collaborators.as_ref(), &no_clients());
        let artist = storage
            .artists()
            .by_id(artist_id)
            .await
            .expect("the seeded artist is readable")
            .expect("the seeded artist exists");
        let subs = strategy
            .plan(&artist, at(10_000))
            .await
            .expect("the artist plans");
        let sub = subs.first().expect("the seeded album is planned");

        let started = std::time::Instant::now();
        let found = strategy
            .search(sub, Some(BUDGET), at(10_000))
            .await
            .expect("the album search succeeds");
        let elapsed = started.elapsed();

        assert!(
            matches!(&found.value, PlanOutcome::Releases(releases) if releases.is_empty()),
            "nothing is found inside the budget",
        );
        assert!(
            elapsed < BUDGET + SLACK,
            "the album's search ends near its {BUDGET:?} budget, not after the {STALL:?} torrent search: took {elapsed:?}",
        );
        storage.close().await;
    }

    async fn search_seeded_album(answers: &[(Option<&str>, &[MusicTorrent<'_>])]) -> PlanOutcome {
        search_seeded_album_on(&serve_music_answers(answers).await).await
    }

    async fn search_seeded_album_on(fixture: &MusicFixture) -> PlanOutcome {
        use crate::acquire::strategy::MediaAcquisition as _;

        let TestStorage { storage, dir: _dir } = storage().await;
        let (artist_id, _album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
        seed_indexer(&storage, "primary", &fixture.indexer).await;
        let collaborators = quiet_collaborators(&storage);
        let strategy = super::MusicAcquisition::new(collaborators.as_ref(), &no_clients());
        let artist = storage
            .artists()
            .by_id(artist_id)
            .await
            .expect("the seeded artist is readable")
            .expect("the seeded artist exists");
        let subs = strategy
            .plan(&artist, at(10_000))
            .await
            .expect("the artist plans");
        let sub = subs.first().expect("the seeded album is planned");

        let found = strategy
            .search(sub, None, at(10_000))
            .await
            .expect("the album search succeeds");
        storage.close().await;
        found.value
    }

    // The album's name check refused every torrent the search found, and the
    // artist fallback found no pack: the search says so, with the count and
    // the first five refused titles, instead of returning nothing.
    #[tokio::test]
    async fn an_album_search_whose_every_torrent_is_another_album_is_refused() {
        let other_albums = [
            ("meddle", "Pink Floyd - Meddle (1971) [FLAC]", 160),
            (
                "animals-live",
                "Pink Floyd - Animals (Live In Oakland 1977) [FLAC]",
                150,
            ),
            ("wish", "Pink Floyd - Wish You Were Here (1975) [FLAC]", 140),
            ("the-wall", "Pink Floyd - The Wall (1979) [FLAC]", 130),
            (
                "dark-side",
                "Pink Floyd - The Dark Side Of The Moon (1973) [FLAC]",
                120,
            ),
            (
                "obscured",
                "Pink Floyd - Obscured By Clouds (1972) [FLAC]",
                110,
            ),
        ]
        .map(|(slug, title, seeders)| MusicTorrent {
            slug,
            title,
            seeders,
            files: numbered_flacs(&["Track 1", "Track 2"]),
        });

        let found = search_seeded_album(&[
            (Some(ANIMALS_QUERY), &other_albums),
            (Some(PINK_FLOYD_QUERY), &[]),
        ])
        .await;

        let PlanOutcome::Refused {
            candidates,
            sample_titles,
        } = found
        else {
            panic!("a search whose every torrent is another album is refused");
        };
        let served: BTreeSet<&str> = other_albums.iter().map(|torrent| torrent.title).collect();
        let sampled: BTreeSet<&str> = sample_titles.iter().map(String::as_str).collect();
        assert_eq!(
            (6, 5, 5, true),
            (
                candidates,
                sample_titles.len(),
                sampled.len(),
                sampled.is_subset(&served),
            ),
            "every torrent found is counted and five distinct served titles are kept: {sample_titles:?}",
        );
    }

    // A torrent named for the album whose `.torrent` could not be fetched was
    // never shown to be another album: the search is not a refusal.
    #[tokio::test]
    async fn an_album_search_whose_named_torrent_cannot_be_read_is_unconfirmed() {
        let named = [MusicTorrent {
            slug: "animals",
            title: "Pink Floyd - Animals (1977) [FLAC]",
            seeders: 100,
            files: numbered_flacs(&["Track 1", "Track 2"]),
        }];
        let fixture =
            serve_music_answers(&[(Some(ANIMALS_QUERY), &named), (Some(PINK_FLOYD_QUERY), &[])])
                .await;
        fixture.tracker.reset().await;

        let found = search_seeded_album_on(&fixture).await;

        assert!(
            matches!(found, PlanOutcome::Unconfirmed { candidates: 1 }),
            "an album whose file list could not be read is unconfirmed, not refused as another album",
        );
    }

    #[tokio::test]
    async fn an_album_search_that_finds_no_torrent_returns_no_release() {
        let found = search_seeded_album(&[(None, &[])]).await;

        assert!(
            matches!(&found, PlanOutcome::Releases(releases) if releases.is_empty()),
            "a search that found nothing is no release, not a refusal",
        );
    }

    // The indexer answered with a release that the album's quality profile
    // refuses: the search found something, so it is recorded as every release
    // refused, never as the indexers finding nothing.
    #[tokio::test]
    async fn an_album_search_whose_every_release_is_out_of_profile_is_not_no_results() {
        use cider_storage::ActivitySubject;

        let TestStorage { storage, dir: _dir } = storage().await;
        let (_artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
        seed_download_client(&storage).await;
        let indexer = tv_newznab_mock("Pink Floyd - Animals (1977) [AAC]", RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let collaborators = quiet_collaborators(&storage);
        let client = FakeDownloadClient::new();

        let _metrics =
            music_search_once(&collaborators, &qbit_router(&client), no_throttle(), || {
                at(10_000)
            })
            .await;

        let reason = storage
            .activity_events()
            .latest_search_outcome(&[ActivitySubject::Album(album_id)])
            .await
            .expect("the outcome reads back")
            .map(|stored| stored.outcome.reason().as_str());
        assert_eq!(
            Some("all_refused"),
            reason,
            "a search whose only release fell outside the profile refused it",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_album_tick_with_no_indexer_does_nothing() {
        use cider_storage::{ActivitySubject, TargetSearchOutcome};

        let TestStorage { storage, dir: _dir } = storage().await;
        let (artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
        let collaborators = quiet_collaborators(&storage);
        let clients = item::soulseek_fake(&FakeDownloadClient::new());
        let read = || {
            let storage = storage.clone();
            async move {
                let outcome = storage
                    .activity_events()
                    .latest_search_outcome(&[ActivitySubject::Album(album_id)])
                    .await
                    .expect("the outcome reads back")
                    .map(|stored| stored.outcome);
                let searched = storage
                    .albums()
                    .last_searched(artist_id)
                    .await
                    .expect("the stamps read")
                    .get(&album_id)
                    .copied();
                let empty = storage
                    .albums()
                    .empty_search_cycles(album_id)
                    .await
                    .expect("the count reads");
                (outcome, searched, empty)
            }
        };

        let idle = music_search_once(&collaborators, &clients, no_throttle(), || at(10_000)).await;
        let after_idle = read().await;
        let slskd = item::slskd_answering(&[]).await;
        seed_soulseek_indexer(&storage, &slskd).await;
        let searched =
            music_search_once(&collaborators, &clients, no_throttle(), || at(20_000)).await;

        assert_eq!(
            (
                (TickMetrics::default(), (None, None, Some(0))),
                (
                    1,
                    (
                        Some(TargetSearchOutcome::NoResults),
                        Some(at(20_000)),
                        Some(1)
                    )
                ),
            ),
            ((idle, after_idle), (searched.considered, read().await)),
            "with no indexer the tick searches, stamps, counts and records nothing; once one is \
             enabled it searches and records as before",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_album_search_outcome_is_recorded_on_the_album() {
        use cider_storage::{ActivitySubject, TargetSearchOutcome};

        use crate::acquire::strategy::MediaAcquisition as _;

        let TestStorage { storage, dir: _dir } = storage().await;
        let (artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
        let collaborators = quiet_collaborators(&storage);
        let strategy = super::MusicAcquisition::new(collaborators.as_ref(), &no_clients());
        let artist = storage
            .artists()
            .by_id(artist_id)
            .await
            .expect("the seeded artist is readable")
            .expect("the seeded artist exists");
        let subs = strategy
            .plan(&artist, at(10_000))
            .await
            .expect("the artist plans");
        let sub = subs.first().expect("the seeded album is planned");
        let outcome = TargetSearchOutcome::AllIdentityRejected {
            candidates: 1,
            sample_titles: vec!["Pink Floyd - Meddle (1971) [FLAC]".to_owned()],
        };

        strategy
            .record_search_outcome(sub, &outcome.clone().into(), at(10_000))
            .await
            .expect("the outcome is recorded");

        let stored = storage
            .activity_events()
            .latest_search_outcome(&[ActivitySubject::Album(album_id)])
            .await
            .expect("the outcome reads back")
            .expect("the album has an outcome");
        assert_eq!(
            (ActivitySubject::Album(album_id), at(10_000), outcome),
            (stored.subject, stored.at, stored.outcome),
            "the outcome is stored on the searched album",
        );
        storage.close().await;
    }

    async fn first_album_sub(
        storage: &Storage,
        artist_id: i64,
    ) -> (Arc<MusicCollaborators>, super::AlbumSub) {
        use crate::acquire::strategy::MediaAcquisition as _;

        let collaborators = quiet_collaborators(storage);
        let artist = storage
            .artists()
            .by_id(artist_id)
            .await
            .expect("the seeded artist is readable")
            .expect("the seeded artist exists");
        let sub = super::MusicAcquisition::new(collaborators.as_ref(), &no_clients())
            .plan(&artist, at(10_000))
            .await
            .expect("the artist plans")
            .into_iter()
            .next()
            .expect("the seeded album is planned");
        (collaborators, sub)
    }

    #[tokio::test]
    async fn an_album_search_that_found_nothing_counts_an_empty_cycle() {
        use cider_storage::TargetSearchOutcome;

        use crate::acquire::strategy::MediaAcquisition as _;

        let TestStorage { storage, dir: _dir } = storage().await;
        let (artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
        let (collaborators, sub) = first_album_sub(&storage, artist_id).await;
        let strategy = super::MusicAcquisition::new(collaborators.as_ref(), &no_clients());

        for outcome in [
            TargetSearchOutcome::NoResults,
            TargetSearchOutcome::NoResults,
            TargetSearchOutcome::AllJudged { candidates: 2 },
        ] {
            // As the loop runs a considered album: its outcome, then its stamp.
            strategy
                .record_search_outcome(&sub, &outcome.clone().into(), at(10_000))
                .await
                .expect("the outcome is recorded");
            strategy
                .mark_sub_searched(&sub, at(10_000))
                .await
                .expect("the album is stamped");
        }

        assert_eq!(
            3,
            storage
                .albums()
                .empty_search_cycles(album_id)
                .await
                .expect("the count reads")
                .expect("the album exists"),
            "each album search that found nothing counts one empty cycle, a repeated reason \
             included",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_errored_album_search_neither_counts_nor_resets() {
        use cider_storage::TargetSearchOutcome;

        use crate::acquire::strategy::MediaAcquisition as _;

        let TestStorage { storage, dir: _dir } = storage().await;
        let (artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
        let (collaborators, sub) = first_album_sub(&storage, artist_id).await;
        let strategy = super::MusicAcquisition::new(collaborators.as_ref(), &no_clients());
        storage
            .albums()
            .count_empty_search_cycle(album_id)
            .await
            .expect("an empty search is counted");

        for outcome in [
            TargetSearchOutcome::SearchError,
            TargetSearchOutcome::AvailabilityBlocked,
            TargetSearchOutcome::Grabbed {
                candidates: 1,
                release_title: RELEASE_TITLE.to_owned(),
            },
            TargetSearchOutcome::GrabError {
                candidates: 1,
                release_title: RELEASE_TITLE.to_owned(),
            },
        ] {
            strategy
                .record_search_outcome(&sub, &outcome.clone().into(), at(10_000))
                .await
                .expect("the outcome is recorded");
            strategy
                .mark_sub_searched(&sub, at(10_000))
                .await
                .expect("the album is stamped");
        }

        assert_eq!(
            1,
            storage
                .albums()
                .empty_search_cycles(album_id)
                .await
                .expect("the count reads")
                .expect("the album exists"),
            "an errored or gated search and a grab at search time leave the count as it was",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_album_search_that_missed_a_source_counts_its_cycle_after_two_such_searches() {
        use cider_storage::{SearchEnd, SourceNames, TargetSearchOutcome};

        use crate::acquire::strategy::MediaAcquisition as _;

        let TestStorage { storage, dir: _dir } = storage().await;
        let (artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
        let (collaborators, sub) = first_album_sub(&storage, artist_id).await;
        let strategy = super::MusicAcquisition::new(collaborators.as_ref(), &no_clients());
        let missed = || SourceNames::new(["The Pirate Bay"]);
        let ends = [
            SearchEnd::from(TargetSearchOutcome::SourcesUnavailable { sources: missed() }),
            SearchEnd::new(TargetSearchOutcome::NoResults, missed()),
            SearchEnd::new(TargetSearchOutcome::AllRefused { candidates: 2 }, missed()),
            SearchEnd::from(TargetSearchOutcome::NoResults),
        ];
        let mut counts = Vec::new();
        for end in ends {
            strategy
                .record_search_outcome(&sub, &end, at(10_000))
                .await
                .expect("the outcome is recorded");
            strategy
                .mark_sub_searched(&sub, at(10_000))
                .await
                .expect("the album is stamped");
            counts.push(
                storage
                    .albums()
                    .empty_search_cycles(album_id)
                    .await
                    .expect("the count reads")
                    .expect("the album exists"),
            );
        }

        assert_eq!(
            vec![0, 0, 1, 2],
            counts,
            "a search no source could answer counts nothing, one that missed a source counts \
             once the two searches before it missed one too, and one that missed none counts",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_loop_search_that_found_nothing_counts_an_empty_cycle() {
        use cider_storage::ActivitySubject;

        let TestStorage { storage, dir: _dir } = storage().await;
        let (_artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
        let indexer =
            serve_empty_searches(std::time::Duration::ZERO, std::time::Duration::ZERO).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let collaborators = quiet_collaborators(&storage);

        let _metrics =
            music_search_once(&collaborators, &no_clients(), no_throttle(), || at(10_000)).await;

        let reason = storage
            .activity_events()
            .latest_search_outcome(&[ActivitySubject::Album(album_id)])
            .await
            .expect("the outcome reads back")
            .map(|stored| stored.outcome.reason().as_str());
        assert_eq!(
            (Some("no_results"), 1),
            (
                reason,
                storage
                    .albums()
                    .empty_search_cycles(album_id)
                    .await
                    .expect("the count reads")
                    .expect("the album exists"),
            ),
            "the loop's album search that found nothing counts one empty cycle",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_search_missing_that_found_nothing_counts_no_empty_cycle() {
        use cider_storage::ActivitySubject;

        let TestStorage { storage, dir: _dir } = storage().await;
        let (artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
        let indexer =
            serve_empty_searches(std::time::Duration::ZERO, std::time::Duration::ZERO).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let collaborators = quiet_collaborators(&storage);
        let artist = storage
            .artists()
            .by_id(artist_id)
            .await
            .expect("the seeded artist is readable")
            .expect("the seeded artist exists");

        let summary = super::search_artist_missing_now(
            collaborators.as_ref(),
            &no_clients(),
            &artist,
            at(10_000),
        )
        .await;

        let reason = storage
            .activity_events()
            .latest_search_outcome(&[ActivitySubject::Album(album_id)])
            .await
            .expect("the outcome reads back")
            .map(|stored| stored.outcome.reason().as_str());
        assert_eq!(
            (1, Some("no_results"), 0),
            (
                summary.considered,
                reason,
                storage
                    .albums()
                    .empty_search_cycles(album_id)
                    .await
                    .expect("the count reads")
                    .expect("the album exists"),
            ),
            "an operator's search-missing that found nothing records its outcome and counts no \
             empty cycle",
        );
        storage.close().await;
    }

    // A search none of whose indexers answered — the album search and the
    // artist fallback after it — found nothing because it never got an answer:
    // it is a search error, not "no results".
    #[tokio::test]
    async fn an_album_search_no_indexer_answered_is_a_search_error() {
        use cider_storage::{ActivitySubject, TargetSearchOutcome};

        let TestStorage { storage, dir: _dir } = storage().await;
        let (_artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
        let broken = cider_test_support::mocks::failing_newznab_mock().await;
        seed_indexer(&storage, "broken", &broken).await;
        let collaborators = quiet_collaborators(&storage);

        let metrics =
            music_search_once(&collaborators, &no_clients(), no_throttle(), || at(10_000)).await;

        let outcome = storage
            .activity_events()
            .latest_search_outcome(&[ActivitySubject::Album(album_id)])
            .await
            .expect("the outcome reads back")
            .map(|stored| stored.outcome);
        assert_eq!(
            (
                TickMetrics {
                    considered: 1,
                    errored: 1,
                    ..TickMetrics::default()
                },
                Some(TargetSearchOutcome::SearchError),
            ),
            (metrics, outcome),
            "the search whose only indexer failed is errored and recorded as a search error",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_failed_soulseek_leg_fails_the_loops_album_search() {
        use cider_storage::{ActivitySubject, TargetSearchOutcome};

        let TestStorage { storage, dir: _dir } = storage().await;
        let (_artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
        let torrent = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "primary", &torrent).await;
        let search_server = MockServer::start().await;
        mount_slsk_search(&search_server).await;
        seed_soulseek_indexer(&storage, &search_server).await;
        // The leg records each matched folder's file count, so it fails here.
        cider_test_support::drop_table(&storage, "soulseek_match_expectations").await;
        let collaborators = quiet_collaborators(&storage);

        let metrics =
            music_search_once(&collaborators, &no_clients(), no_throttle(), || at(10_000)).await;

        let outcome = storage
            .activity_events()
            .latest_search_outcome(&[ActivitySubject::Album(album_id)])
            .await
            .expect("the outcome reads back")
            .map(|stored| stored.outcome);
        assert_eq!(
            (
                TickMetrics {
                    considered: 1,
                    errored: 1,
                    ..TickMetrics::default()
                },
                Some(TargetSearchOutcome::SearchError),
            ),
            (metrics, outcome),
            "the torrent release the search found is not offered past the failed Soulseek leg",
        );
        storage.close().await;
    }

    // An indexer that fails hides none of the others' releases, and the album
    // picker names it, so the operator sees whose releases are missing.
    #[tokio::test]
    async fn the_album_picker_names_a_failed_indexer_beside_the_releases_of_the_others() {
        use cider_api::music_routes::port::ArtistLibrary;
        use cider_search::IndexerFailureView;
        use cider_test_support::mocks::{NEWZNAB_ERROR_REASON, newznab_error_mock};

        let TestStorage { storage, dir: _dir } = storage().await;
        let (artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
        let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        let broken = newznab_error_mock().await;
        seed_indexer(&storage, "primary", &indexer).await;
        seed_indexer(&storage, "broken", &broken).await;
        let collaborators = quiet_collaborators(&storage);

        let found = ArtistLibrary::search_album(collaborators.as_ref(), artist_id, album_id)
            .await
            .expect("the picker search succeeds");

        assert_eq!(
            (
                vec![RELEASE_TITLE.to_owned()],
                vec![IndexerFailureView {
                    indexer: "broken".to_owned(),
                    reason: NEWZNAB_ERROR_REASON.to_owned(),
                }],
            ),
            (
                found
                    .releases
                    .into_iter()
                    .map(|release| release.title)
                    .collect::<Vec<_>>(),
                found.failures,
            ),
            "the answering indexer's release is offered and the failed indexer named",
        );
        storage.close().await;
    }

    async fn seed_another_album(storage: &Storage, artist_id: i64, title: &str, track_count: u16) {
        let album = storage
            .albums()
            .create(&NewAlbum {
                artist_id,
                mb_id: None,
                title: title.to_owned(),
                release_type: ReleaseType::Album,
                released_at: Some(at(100)),
                monitored: true,
            })
            .await
            .expect("album");
        for number in 1..=track_count {
            storage
                .tracks()
                .create(&NewTrack {
                    album_id: album.id,
                    mb_id: None,
                    disc_number: 1,
                    track_number: number,
                    title: format!("Track {number}"),
                    duration_ms: Some(200_000),
                })
                .await
                .expect("track");
        }
    }

    async fn serve_stalled_album_searches(
        feed: crate::search_budget::test::StalledFeed,
    ) -> MockServer {
        use wiremock::Mock;
        use wiremock::matchers::{method, path, query_param};

        let indexer = MockServer::start().await;
        mount_search(&indexer, Some(PINK_FLOYD_QUERY), EMPTY_FEED, Some(1)).await;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("t", "search"))
            .respond_with(feed)
            .mount(&indexer)
            .await;
        indexer
    }

    // Search-missing runs inline behind the router's request timeout — an
    // artist's run that handed every album a fresh budget answered a bodyless
    // 503 at 30s — so an artist's albums share ONE budget, and the albums the
    // budget never reaches are left for the automatic loop and counted, not
    // searched. The album the budget cuts short is a search error: once nothing
    // is left its artist fallback never starts, so the fallback's prompt answer
    // can never turn it into "no results".
    #[tokio::test]
    async fn search_missing_over_many_albums_ends_at_its_aggregate_budget() {
        use std::time::Duration;

        use crate::search_budget::test::{freeze_clock, stalled_feed, step_once_asked};

        const BUDGET: Duration = Duration::from_secs(6);
        const STEP: Duration = Duration::from_millis(1);
        let TestStorage { storage, dir: _dir } = storage().await;
        let (artist_id, _album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
        for title in ["Meddle", "Wish You Were Here", "The Wall"] {
            seed_another_album(&storage, artist_id, title, 2).await;
        }
        let (feed, mut asks) = stalled_feed();
        let indexer = serve_stalled_album_searches(feed).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let collaborators = quiet_collaborators(&storage);
        let strategy = super::MusicAcquisition::new(collaborators.as_ref(), &no_clients());
        let artist = storage
            .artists()
            .by_id(artist_id)
            .await
            .expect("the seeded artist is readable")
            .expect("the seeded artist exists");

        let _frozen = freeze_clock();
        let started = tokio::time::Instant::now();
        let metrics = step_once_asked(
            crate::acquire::engine::run_search_missing(&strategy, &artist, || at(10_000), BUDGET),
            &mut asks,
            1,
            BUDGET + STEP,
        )
        .await
        .expect("search-missing runs");

        assert_eq!(
            (
                BUDGET + STEP,
                TickMetrics {
                    considered: 1,
                    errored: 1,
                    unreached: 3,
                    ..TickMetrics::default()
                },
            ),
            (started.elapsed(), metrics),
            "the run ends at its budget: the album it cut short is a search error, and the three \
             after it are left unreached",
        );
        storage.close().await;
    }

    // One hanging indexer must not cost a search-missing album the release a
    // healthy indexer already returned: each indexer is cut at what is left of
    // the budget, and the answering one's release is still grabbed.
    #[tokio::test]
    async fn search_missing_keeps_the_answering_indexers_release_when_another_hangs() {
        use std::time::Duration;

        const BUDGET: Duration = Duration::from_secs(2);
        const STALL: Duration = Duration::from_secs(10);
        // Waiting out the hanging indexer adds most of its STALL; this much
        // slack over the budget still catches that on a loaded runner.
        const SLACK: Duration = Duration::from_secs(5);
        let TestStorage { storage, dir: _dir } = storage().await;
        let (artist_id, _album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
        seed_download_client(&storage).await;
        let answering = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
        seed_indexer(&storage, "answering", &answering).await;
        let hanging = serve_empty_searches(STALL, Duration::ZERO).await;
        seed_indexer(&storage, "hanging", &hanging).await;
        let collaborators = quiet_collaborators(&storage);
        let client = FakeDownloadClient::new();
        let routed = qbit_router(&client);
        let strategy = super::MusicAcquisition::new(collaborators.as_ref(), &routed);
        let artist = storage
            .artists()
            .by_id(artist_id)
            .await
            .expect("the seeded artist is readable")
            .expect("the seeded artist exists");

        let started = std::time::Instant::now();
        let metrics =
            crate::acquire::engine::run_search_missing(&strategy, &artist, || at(10_000), BUDGET)
                .await
                .expect("search-missing runs");
        let elapsed = started.elapsed();

        assert!(
            elapsed < BUDGET + SLACK,
            "the run ends near its {BUDGET:?} budget, not after the hanging indexer's {STALL:?}: took {elapsed:?}",
        );
        assert_eq!(
            TickMetrics {
                considered: 1,
                grabbed: 1,
                rejected: 0,
                errored: 0,
                unmatched: 0,
                unreached: 0,
            },
            metrics,
            "the answering indexer's release is grabbed",
        );
        assert_eq!(Some(RELEASE_MAGNET.to_owned()), client.last_enqueued_url());
        storage.close().await;
    }

    // The album query answers with nothing, the Soulseek leg runs to the picker's budget
    // without answering, and the
    // artist-pack fallback's search would stall long past it. The fallback may
    // only spend what the Soulseek leg left — none — so the picker answers at its
    // budget, inside the router's request timeout.
    #[tokio::test]
    async fn the_picker_answers_at_its_budget_when_soulseek_spends_it_before_the_fallback() {
        use std::time::Duration;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, ResponseTemplate};

        const BUDGET: Duration = Duration::from_secs(3);
        const STALL: Duration = Duration::from_secs(10);
        // A fallback started on a fresh budget adds its whole STALL; this much
        // slack over the budget still catches that on a loaded runner.
        const SLACK: Duration = Duration::from_secs(5);
        let TestStorage { storage, dir: _dir } = storage().await;
        let (artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
        let indexer = serve_empty_searches(Duration::ZERO, STALL).await;
        seed_indexer(&storage, "primary", &indexer).await;
        let slskd = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v0/searches"))
            .respond_with(ResponseTemplate::new(201).set_delay(STALL))
            .mount(&slskd)
            .await;
        seed_soulseek_indexer(&storage, &slskd).await;
        let collaborators = quiet_collaborators(&storage);

        let started = std::time::Instant::now();
        let offered = collaborators
            .search_album_within(artist_id, album_id, BUDGET)
            .await
            .expect("the picker search succeeds")
            .releases;
        let elapsed = started.elapsed();

        assert!(offered.is_empty(), "nothing is offered: {offered:?}");
        assert!(
            elapsed < BUDGET + SLACK,
            "the picker answers at its {BUDGET:?} budget, not after the fallback's {STALL:?} search: took {elapsed:?}",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn the_loop_grabs_a_correctly_named_torrent_whose_files_are_the_album() {
        let enqueued = loop_enqueued(
            "Queen",
            "Jazz",
            &QUEEN_JAZZ_TRACKS,
            &[MusicTorrent {
                slug: "queen-jazz",
                title: "Queen - Jazz (1978) [FLAC]",
                seeders: 40,
                files: numbered_flacs(&QUEEN_JAZZ_TRACKS),
            }],
        )
        .await;
        assert_eq!(
            grabbed_once("queen-jazz"),
            enqueued,
            "the album's own correctly named torrent is grabbed",
        );
    }

    #[tokio::test]
    async fn the_loop_grabs_a_scene_named_torrent_whose_files_are_the_album() {
        let files = (1..)
            .zip(QUEEN_JAZZ_TRACKS)
            .map(|(number, title): (u8, &str)| {
                format!(
                    "{number:02}-queen-{}.flac",
                    title.to_lowercase().replace('\'', "").replace(' ', "_")
                )
            })
            .chain(["00-queen-jazz-web-2011.nfo".to_owned()])
            .collect();
        let enqueued = loop_enqueued(
            "Queen",
            "Jazz",
            &QUEEN_JAZZ_TRACKS,
            &[MusicTorrent {
                slug: "queen-jazz-web",
                title: "Queen-Jazz-WEB-2011-ENRiCH",
                seeders: 40,
                files,
            }],
        )
        .await;
        assert_eq!(
            grabbed_once("queen-jazz-web"),
            enqueued,
            "the album's own scene-named torrent is grabbed",
        );
    }

    #[derive(Debug, PartialEq, Eq)]
    struct Enqueued {
        count: usize,
        // The fixture slug of the last enqueued `.torrent` (its full URL when it is not one of the served fixtures).
        last: Option<String>,
    }

    fn grabbed_once(slug: &str) -> Enqueued {
        Enqueued {
            count: 1,
            last: Some(slug.to_owned()),
        }
    }

    struct MusicTorrent<'fixture> {
        slug: &'fixture str,
        title: &'fixture str,
        seeders: u32,
        files: Vec<String>,
    }

    struct MusicFixture {
        indexer: MockServer,
        tracker: MockServer,
    }

    fn numbered_flacs(titles: &[&str]) -> Vec<String> {
        (1..)
            .zip(titles)
            .map(|(number, title): (u8, &&str)| format!("{number:02} - {title}.flac"))
            .chain(["cover.jpg".to_owned()])
            .collect()
    }

    fn owned_titles(titles: &[&str]) -> Vec<String> {
        titles.iter().map(|title| (*title).to_owned()).collect()
    }

    async fn serve_music_torrents(torrents: &[MusicTorrent<'_>]) -> MusicFixture {
        serve_music_answers(&[(None, torrents)]).await
    }

    // A query of `None` answers every search.
    async fn serve_music_answers(answers: &[(Option<&str>, &[MusicTorrent<'_>])]) -> MusicFixture {
        let fixture = MusicFixture {
            indexer: MockServer::start().await,
            tracker: MockServer::start().await,
        };
        for (query, torrents) in answers {
            let mut links = Vec::new();
            for torrent in *torrents {
                let components: Vec<Vec<&str>> = torrent
                    .files
                    .iter()
                    .map(|file| file.split('/').collect())
                    .collect();
                let entries: Vec<(&[&str], u64)> = components
                    .iter()
                    .map(|component| (component.as_slice(), 30_000_000))
                    .collect();
                mount_torrent(
                    &fixture.tracker,
                    &format!("/{}.torrent", torrent.slug),
                    build_pack_torrent(torrent.title, &entries),
                )
                .await;
                links.push(format!(
                    "{}/{}.torrent",
                    fixture.tracker.uri(),
                    torrent.slug
                ));
            }
            let items: Vec<FeedItem<'_>> = torrents
                .iter()
                .zip(&links)
                .map(|(torrent, link)| FeedItem {
                    length: 400_000_000,
                    seeders: Some(torrent.seeders),
                    ..torznab_item(torrent.title, link, 3040)
                })
                .collect();
            mount_search(&fixture.indexer, *query, &feed(&items), None).await;
        }
        fixture
    }

    fn enqueued_slugs(client: &FakeDownloadClient, tracker: &MockServer) -> Enqueued {
        let prefix = format!("{}/", tracker.uri());
        let last = client.last_enqueued_url().map(|url| {
            url.strip_prefix(&prefix)
                .and_then(|rest| rest.strip_suffix(".torrent"))
                .map_or_else(|| url.clone(), str::to_owned)
        });
        Enqueued {
            count: client.enqueued_count(),
            last,
        }
    }

    async fn loop_enqueued(
        artist: &str,
        album: &str,
        tracks: &[&str],
        torrents: &[MusicTorrent<'_>],
    ) -> Enqueued {
        let TestStorage { storage, dir: _dir } = storage().await;
        let _seeded = seed_album_with_titles(
            &storage,
            artist,
            album,
            &owned_titles(tracks),
            Some(at(100)),
        )
        .await;
        seed_download_client(&storage).await;
        let fixture = serve_music_torrents(torrents).await;
        seed_indexer(&storage, "primary", &fixture.indexer).await;
        let collaborators = quiet_collaborators(&storage);
        let client = FakeDownloadClient::new();

        let routed = qbit_router(&client);
        let _metrics =
            music_search_once(&collaborators, &routed, no_throttle(), || at(10_000)).await;

        let enqueued = enqueued_slugs(&client, &fixture.tracker);
        storage.close().await;
        enqueued
    }

    async fn refuse_newest_grab_track_by_track(storage: &Storage, album_id: i64) -> String {
        const REASON: &str = "completed download matched no track of its album";
        let repo = storage.grab_history();
        let grab = repo
            .list()
            .await
            .expect("grabs")
            .pop()
            .expect("the album's grab");
        assert!(
            storage
                .blocklist()
                .insert_for_grab(
                    &grab,
                    REASON,
                    11_000,
                    BlocklistKind::Matcher {
                        version: MatcherVersion::new(cider_import::MATCHER_VERSION),
                    },
                )
                .await
                .expect("the matcher entry"),
            "the matcher entry is written",
        );
        repo.fail_by_id(grab.id, REASON, 11_000)
            .await
            .expect("the grab is retired");
        repo.stamp_matcher_version(
            grab.download_client,
            &grab.external_id.clone().expect("handle"),
            album_id,
            MatcherVersion::new(cider_import::MATCHER_VERSION),
        )
        .await
        .expect("the verdict is stamped");
        grab.release_id
    }
}
