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

use std::collections::{BTreeMap, BTreeSet};
use std::num::{NonZeroU32, NonZeroUsize};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use jiff::{SignedDuration, Timestamp};

use cider_common::detached;
use cider_core::{
    Album, Artist, GrabTargetKind, QualityProfile, SearchTurn, SearchedItem, Sought, Track,
};
use cider_download::{FileSelection, ReleaseUrlKind};
use cider_events::EventBus;
use cider_import::ImportError;
use cider_import::music::{NameRule, StatedLengths};
use cider_import::reference;
use cider_search::{
    AlbumCandidates, CandidatesFor, ClientRouter, Diagnosed, GrabFiles, JudgedReleases, PushTarget,
    ReleaseView, SearchService, TakenFile,
};
use cider_storage::{
    ActivitySubject, AlbumEntry, AlbumTracks, ConsecutiveFailures, EntryGrab, GrabTarget,
    MatcherVersion, RetryScope, SearchCycle, SearchEnd, Storage, WebhooksSettings,
};
use tokio::sync::Notify;
use tokio::time::Instant;

use super::fill::{NameHolders, TrackFillAcquisition};
use super::{MusicCollaborators, album_query};
use crate::acquire;
use crate::acquire::StoredClients;
use crate::acquire::engine;
use crate::acquire::query::{self, SearchCategories};
use crate::acquire::strategy::{
    Candidate, GrabFailure, MatchPolicy, MediaAcquisition, PlanOutcome, TickMetrics,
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

    // A search whose every copy is refused for its names or lengths found
    // nothing acceptable, whatever its torrents' names said.
    async fn landable(
        &self,
        sub: &AlbumSub,
        found: AlbumCandidates,
        until: Option<Instant>,
    ) -> Result<Diagnosed<PlanOutcome>, ImportError> {
        let candidates = found.kept.len();
        let kept = self.free_to_land(sub, found.kept, until).await?;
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
    // judged by their names and lengths.
    async fn free_to_land(
        &self,
        sub: &AlbumSub,
        candidates: Vec<ReleaseView>,
        until: Option<Instant>,
    ) -> Result<Vec<ReleaseView>, ImportError> {
        if candidates
            .iter()
            .all(|candidate| !matches!(candidate.files, GrabFiles::AlbumFolder { .. }))
        {
            return Ok(candidates);
        }
        let missing = self
            .collaborators
            .storage()
            .tracks()
            .wanted_without_file(sub.album.id)
            .await?;
        self.folders_free_to_land(sub, &missing, candidates, until)
            .await
    }

    // A folder whose file for every missing track would land on a name another
    // file holds, or is refused for its length, imports nothing, so no grab of
    // it starts.
    async fn folders_free_to_land(
        &self,
        sub: &AlbumSub,
        missing: &[Track],
        candidates: Vec<ReleaseView>,
        until: Option<Instant>,
    ) -> Result<Vec<ReleaseView>, ImportError> {
        if missing.is_empty() {
            return Ok(candidates);
        }
        let storage = self.collaborators.storage();
        let tracks = storage.tracks().by_album(sub.album.id).await?;
        let mut folders = FolderGate {
            album: &sub.album,
            missing,
            names: NameHolders::read(storage, &sub.album, &sub.artist, NameRule::Album).await?,
            a_name_is_free: false,
            lengths: StatedLengths::new(self.collaborators.metadata.as_ref(), &sub.album, &tracks),
            until,
            unanswered: false,
        };
        let mut kept = Vec::with_capacity(candidates.len());
        let mut too_far = Vec::new();
        for candidate in candidates {
            let landing = match &candidate.files {
                GrabFiles::AlbumFolder { extensions, taken } => {
                    folders.landing(extensions, taken).await?
                }
                GrabFiles::Whole | GrabFiles::Pack(_) | GrabFiles::Track(_) => Landing::Possible,
            };
            match landing {
                Landing::Possible => kept.push(candidate),
                Landing::NamesHeld => {}
                Landing::TooFar(copy) => too_far.push(copy),
            }
        }
        self.collaborators
            .held_names()
            .note_album(&sub.album, folders.holder());
        if let Some(copy) = too_far.first() {
            tracing::info!(
                album_id = sub.album.id,
                album = %sub.album.title,
                song = %copy.song.title,
                copy_secs = copy.secs,
                track_ms = copy.song.duration_ms,
                folders = too_far.len(),
                "album search passes over folders whose copy of a missing song the import would refuse: MusicBrainz lists another length",
            );
        }
        Ok(kept)
    }
}

// Whether a grab of a folder can bring the album a song it misses.
enum Landing<'search> {
    Possible,
    NamesHeld,
    // The first copy the import would refuse for its length.
    TooFar(FarCopy<'search>),
}

struct FarCopy<'search> {
    song: &'search Track,
    secs: NonZeroU32,
}

// One album search's folders, judged as the import would judge their files.
struct FolderGate<'search> {
    album: &'search Album,
    missing: &'search [Track],
    names: NameHolders<'search>,
    a_name_is_free: bool,
    lengths: StatedLengths<'search>,
    until: Option<Instant>,
    // Once MusicBrainz did not answer, no length is judged in this search.
    unanswered: bool,
}

impl<'search> FolderGate<'search> {
    async fn landing(
        &mut self,
        extensions: &BTreeSet<String>,
        taken: &[TakenFile],
    ) -> Result<Landing<'search>, ImportError> {
        let mut landing = Landing::NamesHeld;
        for song in self.missing {
            if !matches!(landing, Landing::Possible)
                && self.names.any_free(song, extensions).await?
            {
                self.a_name_is_free = true;
                landing = match (self.too_far(song, taken).await, landing) {
                    (None, _) => Landing::Possible,
                    (Some(_later), Landing::TooFar(first)) => Landing::TooFar(first),
                    (Some(copy), _) => Landing::TooFar(copy),
                };
            }
        }
        Ok(landing)
    }

    // Two songs of one title are told apart by the numbers of their files.
    async fn too_far(
        &mut self,
        song: &'search Track,
        taken: &[TakenFile],
    ) -> Option<FarCopy<'search>> {
        let mut too_far = None;
        for file in taken.iter().filter(|file| file.title == song.title) {
            if let Some(secs) = file.length_secs
                && self.refuses(song, &file.path, secs).await
            {
                too_far = Some(FarCopy { song, secs });
            }
        }
        too_far
    }

    async fn refuses(&mut self, song: &'search Track, file: &str, secs: NonZeroU32) -> bool {
        if self.unanswered {
            return false;
        }
        let judged = self.lengths.refuses(song, Path::new(file), secs);
        let answer = match self.until {
            Some(until) => tokio::time::timeout_at(until, judged).await,
            None => Ok(judged.await),
        };
        match answer {
            Ok(Ok(refused)) => refused,
            Ok(Err(err)) => {
                tracing::info!(album_id = self.album.id, error = %err, "album search keeps an album's folders whatever length their files state: MusicBrainz did not list the lengths");
                self.unanswered = true;
                false
            }
            Err(_elapsed) => {
                tracing::info!(
                    album_id = self.album.id,
                    "album search keeps an album's folders whatever length their files state: its time ran out before MusicBrainz listed the lengths"
                );
                self.unanswered = true;
                false
            }
        }
    }

    // One file holding a name, while no folder has a free one.
    fn holder(&self) -> Option<&Path> {
        if self.a_name_is_free {
            None
        } else {
            self.names.any_holder()
        }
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
    type LeftToOthers = ();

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
        let until = deadline.and_then(|left| Instant::now().checked_add(left));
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
            None => self.landable(sub, found, until).await,
        }
    }

    async fn record_grab(
        &self,
        sub: &AlbumSub,
        release: &ReleaseView,
        now: Timestamp,
    ) -> Result<(), GrabFailure<()>> {
        let storage = self.collaborators.storage().clone();
        let events = self.collaborators.events().clone();
        let adapter_cache = self.collaborators.adapter_cache.clone();
        let clients = Arc::clone(&self.clients);
        let album = sub.album.clone();
        let release = release.clone();
        // The grab outlives this call, so it searches through the clones it owns.
        detached::run(async move {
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
        .map_err(GrabFailure::from)
    }

    async fn record_grab_failure(
        &self,
        sub: &AlbumSub,
        release: &ReleaseView,
        _left_to_others: (),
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
        pack: match &release.files {
            GrabFiles::Pack(selection) => selection.clone(),
            GrabFiles::Whole | GrabFiles::AlbumFolder { .. } | GrabFiles::Track(_) => {
                FileSelection::Whole
            }
        },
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
mod test;
