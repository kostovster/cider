//! Item fill: the music search loop's second pass, which searches a partly
//! filled album's missing tracks, and a one-song album's song, one by one once
//! the album's own searches found nothing, and grabs a copy of just that track
//! from whatever release holds it.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use jiff::Timestamp;

use cider_common::detached;
use cider_core::{
    Album, Artist, GrabTargetKind, QualityProfile, SearchTurn, SearchedItem, Sought, Track,
};
use cider_download::ReleaseUrlKind;
use cider_import::ImportError;
use cider_import::music::{CopyNames, NameRule};
use cider_import::reference;
use cider_search::{
    ClientRouter, Credit, Diagnosed, GrabFiles, PeerFolder, PushTarget, ReleaseView, SearchService,
    TrackRequest, WantedTrack,
};
use cider_storage::{
    ConsecutiveFailures, GrabTarget, MatcherVersion, NewGrabRefusal, SearchEnd, Storage,
    StorageError,
};

use super::MusicCollaborators;
use crate::acquire;
use crate::acquire::query::SearchCategories;
use crate::acquire::strategy::{
    Candidate, GrabFailure, MatchPolicy, MediaAcquisition, PlanOutcome,
};

// Each a Soulseek search, under the search budget the album searches share.
const ITEM_SEARCHES_PER_TICK: usize = 8;

/// The item pass's strategy: a scope is an album item fill takes, a sub-scope
/// one of its missing tracks.
pub struct TrackFillAcquisition<'a> {
    collaborators: &'a MusicCollaborators,
    clients: Arc<dyn ClientRouter>,
}

impl<'a> TrackFillAcquisition<'a> {
    pub fn new(collaborators: &'a MusicCollaborators, clients: &Arc<dyn ClientRouter>) -> Self {
        Self {
            collaborators,
            clients: Arc::clone(clients),
        }
    }

    // A copy whose name in the album's folder another file holds would land
    // nothing, so no grab of it starts.
    async fn free_to_land(
        &self,
        sub: &TrackSub,
        releases: Vec<ReleaseView>,
    ) -> Result<Vec<ReleaseView>, ImportError> {
        let mut names = NameHolders::read(
            self.collaborators.storage(),
            &sub.album,
            &sub.artist,
            NameRule::Item,
        )
        .await?;
        let mut kept = Vec::with_capacity(releases.len());
        for release in releases {
            let free = match &release.files {
                GrabFiles::Track(copy) => {
                    let extension = Path::new(copy).extension().unwrap_or_default();
                    !names
                        .holds(&sub.track, &extension.to_string_lossy())
                        .await?
                }
                GrabFiles::Whole | GrabFiles::AlbumFolder { .. } | GrabFiles::Pack(_) => true,
            };
            if free {
                kept.push(release);
            }
        }
        if names.asked_any() {
            self.collaborators
                .held_names()
                .note_track(&sub.track, names.any_holder());
        }
        Ok(kept)
    }
}

/// Where an import would land the copies of one album's tracks.
pub struct NameHolders<'album> {
    names: CopyNames<'album>,
    asked: BTreeMap<(i64, String), Option<PathBuf>>,
}

impl<'album> NameHolders<'album> {
    /// The names of `album`'s copies, credited to its `artist`, held by
    /// `rule`.
    pub async fn read(
        storage: &Storage,
        album: &'album Album,
        artist: &'album Artist,
        rule: NameRule,
    ) -> Result<Self, ImportError> {
        Ok(Self {
            names: CopyNames::read(storage, album, artist, rule).await?,
            asked: BTreeMap::new(),
        })
    }

    /// Whether another file holds the name a copy of `track` in `extension`
    /// would take.
    pub async fn holds(&mut self, track: &Track, extension: &str) -> Result<bool, ImportError> {
        let holder = match self.asked.entry((track.id, extension.to_owned())) {
            Entry::Occupied(known) => known.into_mut(),
            Entry::Vacant(unknown) => unknown.insert(self.names.holder(track, extension).await?),
        };
        Ok(holder.is_some())
    }

    /// Whether a copy in one of `extensions` of one of `tracks` would land on
    /// a name no other file holds.
    pub async fn any_free(
        &mut self,
        tracks: &[Track],
        extensions: &BTreeSet<String>,
    ) -> Result<bool, ImportError> {
        let mut free = false;
        for track in tracks {
            for extension in extensions {
                if !free {
                    free = !self.holds(track, extension).await?;
                }
            }
        }
        Ok(free)
    }

    pub fn asked_any(&self) -> bool {
        !self.asked.is_empty()
    }

    /// One file found holding an asked name.
    pub fn any_holder(&self) -> Option<&Path> {
        self.asked.values().flatten().next().map(PathBuf::as_path)
    }
}

/// An album item fill takes, with its missing tracks, the never searched and
/// least recently searched first.
pub struct ItemAlbum {
    artist: Artist,
    album: Album,
    missing: Vec<(Track, Option<Timestamp>)>,
}

impl ItemAlbum {
    fn oldest_search(&self) -> Option<Timestamp> {
        self.missing
            .first()
            .and_then(|(_track, searched)| *searched)
    }
}

/// One missing track's search.
pub struct TrackSub {
    artist: Artist,
    album: Album,
    track: Track,
    profile: QualityProfile,
    wanted: WantedTrack,
    searched: Option<Timestamp>,
    judged: HashSet<String>,
}

/// The peer folders and releases of every open grab when it was read.
pub struct OpenGrabs {
    folders: HashSet<PeerFolder>,
    releases: HashSet<String>,
}

impl OpenGrabs {
    pub async fn read(storage: &Storage) -> Result<Self, StorageError> {
        let open = storage.grab_history().open_grabs().await?;
        Ok(Self {
            folders: open
                .iter()
                .filter_map(|grab| {
                    grab.external_id
                        .as_deref()
                        .and_then(cider_search::peer_folder)
                })
                .collect(),
            releases: open.into_iter().map(|grab| grab.release_id).collect(),
        })
    }

    pub const fn folders(&self) -> &HashSet<PeerFolder> {
        &self.folders
    }

    // A file is held through its folded album folder, a Soulseek batch's handle.
    fn holds_item(&self, release: &ReleaseView) -> bool {
        self.releases.contains(&release.release_id)
            || cider_search::peer_file_folder(&release.download_url)
                .is_some_and(|folder| self.folders.contains(&folder))
    }
}

/// The tracks whose copies item fill passes over, and the albums whose
/// folders the album search passes over, because other files hold the names
/// they would take, as this process last read them.
#[derive(Debug, Default)]
pub struct HeldNames {
    tracks: HeldSet,
    albums: HeldSet,
}

impl HeldNames {
    // One line when a track starts or stops being held, never one a pass.
    fn note_track(&self, track: &Track, holder: Option<&Path>) -> HeldChange {
        let change = self.tracks.note(track.id, holder.is_some());
        match holder {
            Some(holder) if change == HeldChange::Started => tracing::info!(
                album_id = track.album_id,
                track_id = track.id,
                holder = %holder.display(),
                "item fill passes over a track's copies while another file holds the name they would take",
            ),
            None if change == HeldChange::Stopped => tracing::info!(
                album_id = track.album_id,
                track_id = track.id,
                "item fill takes a track's copies again: the name they would take is free",
            ),
            Some(_) | None => {}
        }
        change
    }

    /// Notes whether a file holding a name, `holder`, passes every folder of
    /// `album` over, logging only a change.
    pub fn note_album(&self, album: &Album, holder: Option<&Path>) -> HeldChange {
        let change = self.albums.note(album.id, holder.is_some());
        match holder {
            Some(holder) if change == HeldChange::Started => tracing::info!(
                album_id = album.id,
                holder = %holder.display(),
                "album search passes over an album's folders while other files hold the names its missing tracks would take",
            ),
            None if change == HeldChange::Stopped => tracing::info!(
                album_id = album.id,
                "album search takes an album's folders again: a name a missing track would take is free",
            ),
            Some(_) | None => {}
        }
        change
    }
}

/// How one note changed whether a held name passes a title's copies over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeldChange {
    Started,
    Stopped,
    Unchanged,
}

#[derive(Debug, Default)]
struct HeldSet(Mutex<BTreeSet<i64>>);

impl HeldSet {
    fn note(&self, id: i64, held: bool) -> HeldChange {
        let mut set = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if held && set.insert(id) {
            HeldChange::Started
        } else if !held && set.remove(&id) {
            HeldChange::Stopped
        } else {
            HeldChange::Unchanged
        }
    }
}

#[derive(Clone, Copy)]
struct ItemGrab {
    album_id: i64,
    track_id: i64,
}

#[async_trait]
impl MediaAcquisition for TrackFillAcquisition<'_> {
    type Scope = ItemAlbum;
    type SubScope = TrackSub;
    type LeftToOthers = ();

    // The album search's own, so a grab claim on an album's tracks holds an
    // item grab of one of them, and the other way round.
    fn loop_kind(&self) -> &'static str {
        "music"
    }

    fn tick_cap(&self) -> Option<NonZeroUsize> {
        NonZeroUsize::new(ITEM_SEARCHES_PER_TICK)
    }

    // The item search chooses its own sources and stores no outcome, so the
    // pass always runs.
    async fn asks_a_source(&self) -> Result<bool, ImportError> {
        Ok(true)
    }

    fn storage(&self) -> &Storage {
        self.collaborators.storage()
    }

    async fn scopes(&self, now: Timestamp) -> Result<Vec<ItemAlbum>, ImportError> {
        let storage = self.collaborators.storage();
        let mut albums = Vec::new();
        for album_id in storage.albums().item_fill_candidates().await? {
            if let Some(album) = item_album(storage, album_id, now).await? {
                albums.push(album);
            }
        }
        albums.sort_by_key(|album| (album.oldest_search(), album.album.id));
        Ok(albums)
    }

    // The scope stamp is not used: each track carries its own.
    fn last_search_at(&self, _scope: &ItemAlbum) -> Option<Timestamp> {
        None
    }

    // A dead post is judged for the titles a grab covers, never a single track.
    async fn owes_retry(&self, _scope: &ItemAlbum, _now: Timestamp) -> Result<bool, ImportError> {
        Ok(false)
    }

    async fn mark_searched(
        &self,
        _scope: &ItemAlbum,
        _turn: SearchTurn,
        _now: Timestamp,
    ) -> Result<(), ImportError> {
        Ok(())
    }

    fn searched_items(&self, sub: &TrackSub, _now: Timestamp) -> Vec<SearchedItem> {
        vec![SearchedItem {
            last_search_at: sub.searched,
            sought: Sought::Missing {
                since: sub.album.missing_since(sub.artist.added_at),
            },
            owes_retry: false,
        }]
    }

    async fn mark_sub_searched(&self, sub: &TrackSub, now: Timestamp) -> Result<(), ImportError> {
        self.collaborators
            .storage()
            .tracks()
            .mark_searched(sub.track.id, now)
            .await
            .map_err(ImportError::from)
    }

    async fn plan(&self, scope: &ItemAlbum, now: Timestamp) -> Result<Vec<TrackSub>, ImportError> {
        let storage = self.collaborators.storage();
        let profile = reference::quality_profile(storage, scope.artist.quality_profile_id).await?;
        let mut subs = Vec::with_capacity(scope.missing.len());
        for (track, searched) in &scope.missing {
            subs.push(TrackSub {
                wanted: WantedTrack {
                    title: track.title.clone(),
                    album: scope.album.title.clone(),
                    artist: scope.artist.name.clone(),
                    credit: Credit::of(&scope.artist),
                    length: track
                        .duration_ms
                        .and_then(|ms| u64::try_from(ms).ok())
                        .map(Duration::from_millis),
                },
                judged: judged_releases(storage, track.id, now).await?,
                artist: scope.artist.clone(),
                album: scope.album.clone(),
                track: track.clone(),
                profile: profile.clone(),
                searched: *searched,
            });
        }
        Ok(subs)
    }

    fn covered(&self, sub: &TrackSub) -> Vec<i64> {
        vec![sub.track.id]
    }

    fn target_label(&self, sub: &TrackSub) -> String {
        format!(
            "{} - {} - {} (track #{})",
            sub.artist.name, sub.album.title, sub.track.title, sub.track.id
        )
    }

    // The search keeps only the copies whose files hold the track.
    fn match_policy(&self, _sub: &TrackSub) -> MatchPolicy {
        MatchPolicy::TrustTargetedQuery
    }

    fn matches(&self, _sub: &TrackSub, _candidate: Candidate<'_>) -> bool {
        true
    }

    fn already_judged(&self, sub: &TrackSub, release: &ReleaseView) -> bool {
        sub.judged.contains(&release.release_id)
    }

    async fn accepts_any(&self, kind: ReleaseUrlKind) -> Result<bool, ImportError> {
        self.clients
            .accepts_any(kind)
            .await
            .map_err(acquire::map_search_error)
    }

    async fn is_wanted(&self, sub: &TrackSub, now: Timestamp) -> Result<bool, ImportError> {
        track_is_wanted(self.collaborators.storage(), &sub.track, now)
            .await
            .map_err(ImportError::from)
    }

    async fn failure_history(&self, sub: &TrackSub) -> Result<ConsecutiveFailures, ImportError> {
        self.collaborators
            .storage()
            .grab_history()
            .item_failures(sub.track.id)
            .await
            .map_err(ImportError::from)
    }

    async fn search(
        &self,
        sub: &TrackSub,
        deadline: Option<Duration>,
        _now: Timestamp,
    ) -> Result<Diagnosed<PlanOutcome>, ImportError> {
        let storage = self.collaborators.storage();
        let found = self
            .collaborators
            .search()
            .search_track(&TrackRequest {
                query: &super::album_query(&sub.artist.name, &sub.track.title),
                categories: &SearchCategories::MUSIC.set(),
                wanted: &sub.wanted,
                profile: &sub.profile,
                target: &super::album_target(&sub.artist.name, &sub.track.title),
                judged: &sub.judged,
                deadline,
            })
            .await
            .map_err(acquire::map_search_error)?;
        let open = OpenGrabs::read(storage).await?;
        let unheld: Vec<ReleaseView> = found
            .kept
            .into_iter()
            .filter(|release| !open.holds_item(release))
            .collect();
        let kept = self.free_to_land(sub, unheld).await?;
        let value = if kept.is_empty() && 0 < found.found {
            PlanOutcome::NoneAcceptable {
                candidates: found.found,
            }
        } else {
            PlanOutcome::Releases(kept)
        };
        Ok(Diagnosed {
            value,
            unmatched: found.unmatched,
            failures: found.failures,
        })
    }

    async fn record_grab(
        &self,
        sub: &TrackSub,
        release: &ReleaseView,
        now: Timestamp,
    ) -> Result<(), GrabFailure<()>> {
        let storage = self.collaborators.storage().clone();
        let adapter_cache = self.collaborators.adapter_cache.clone();
        let clients = Arc::clone(&self.clients);
        let (album_id, track_id) = (sub.album.id, sub.track.id);
        let release = release.clone();
        // The grab outlives this call, so it searches through the clones it owns.
        detached::run(async move {
            grab_track(
                &SearchService::new(&storage, adapter_cache),
                &storage,
                clients.as_ref(),
                ItemGrab { album_id, track_id },
                &release,
                now,
            )
            .await
        })
        .await
        .map_err(GrabFailure::from)
    }

    // A grab that failed before it was recorded leaves nothing for the track:
    // no item grab row exists to fail, a `Failed` track row would back the
    // album off, and the track waits for its next search on its own stamp.
    async fn record_grab_failure(
        &self,
        _sub: &TrackSub,
        _release: &ReleaseView,
        _left_to_others: (),
        _now: Timestamp,
    ) -> Result<(), ImportError> {
        Ok(())
    }

    async fn record_copy_refusal(
        &self,
        sub: &TrackSub,
        release: &ReleaseView,
        reason: &str,
        now: Timestamp,
    ) -> Result<(), ImportError> {
        self.collaborators
            .storage()
            .grab_refusals()
            .record_for_track(
                &NewGrabRefusal {
                    release_id: release.release_id.clone(),
                    title: release.title.clone(),
                    target: Some(GrabTarget {
                        kind: GrabTargetKind::Album,
                        id: sub.album.id,
                    }),
                    indexer: Some(release.served_by.clone()),
                    reason: reason.to_owned(),
                    refused_at: now.as_second(),
                },
                sub.track.id,
            )
            .await
            .map(|_recorded| ())
            .map_err(ImportError::from)
    }

    // No activity subject is a track's, so the album keeps its own outcome.
    async fn record_search_outcome(
        &self,
        sub: &TrackSub,
        end: &SearchEnd,
        _at: Timestamp,
    ) -> Result<(), ImportError> {
        tracing::info!(
            album_id = sub.album.id,
            track_id = sub.track.id,
            outcome = end.outcome().reason().as_str(),
            "music item search of a missing track ended",
        );
        Ok(())
    }
}

async fn item_album(
    storage: &Storage,
    album_id: i64,
    now: Timestamp,
) -> Result<Option<ItemAlbum>, StorageError> {
    let Some(album) = storage.albums().by_id(album_id).await? else {
        return Ok(None);
    };
    if !album.is_out(now) {
        return Ok(None);
    }
    let tracks = storage.tracks().by_album(album_id).await?;
    let with_files = storage
        .track_files()
        .album_track_ids_with_files(album_id)
        .await?;
    let extras = storage.tracks().edition_extras(album_id).await?;
    let downloading = storage.grab_history().has_open_album_grab(album_id).await?;
    let empty_cycles = storage
        .albums()
        .empty_search_cycles(album_id)
        .await?
        .unwrap_or_default();
    let states = tracks.iter().map(|track| {
        cider_core::track_state(
            with_files.contains(&track.id),
            extras.get(&track.id).copied(),
            downloading,
        )
    });
    if !cider_core::takes_item_fill(empty_cycles, states) {
        return Ok(None);
    }
    let Some(artist) = storage.artists().by_id(album.artist_id).await? else {
        return Ok(None);
    };
    let stamps = storage.tracks().last_searched(album_id).await?;
    // The item import lands a copy by its title only within 2 s of a stored
    // length, and few copies carry the recording id that lands one without it.
    let mut missing: Vec<(Track, Option<Timestamp>)> = storage
        .tracks()
        .wanted_without_file(album_id)
        .await?
        .into_iter()
        .filter(|track| track.duration_ms.is_some())
        .map(|track| {
            let searched = stamps.get(&track.id).copied();
            (track, searched)
        })
        .collect();
    // Stable, so tracks searched alike keep their disc and track order.
    missing.sort_by_key(|(_track, searched)| *searched);
    Ok((!missing.is_empty()).then_some(ItemAlbum {
        artist,
        album,
        missing,
    }))
}

async fn track_is_wanted(
    storage: &Storage,
    track: &Track,
    now: Timestamp,
) -> Result<bool, StorageError> {
    let Some(album) = storage.albums().by_id(track.album_id).await? else {
        return Ok(false);
    };
    if !album.is_out(now) {
        return Ok(false);
    }
    let wants_a_file = storage
        .tracks()
        .wanted_without_file(album.id)
        .await?
        .iter()
        .any(|missing| missing.id == track.id);
    if !wants_a_file {
        return Ok(false);
    }
    let history = storage.grab_history();
    Ok(!history.has_open_album_grab(album.id).await?
        && !history.has_open_item_grab(track.id).await?)
}

async fn judged_releases(
    storage: &Storage,
    track_id: i64,
    now: Timestamp,
) -> Result<HashSet<String>, StorageError> {
    let history = storage.grab_history();
    let mut judged: HashSet<String> = history
        .judged_item_releases(track_id, MatcherVersion::new(cider_import::MATCHER_VERSION))
        .await?
        .into_iter()
        .collect();
    judged.extend(
        history
            .failed_item_releases(track_id, now.as_second())
            .await?,
    );
    judged.extend(
        storage
            .grab_refusals()
            .barred_for_track(track_id, now.as_second())
            .await?,
    );
    Ok(judged)
}

// The push records the grab and the file it chose for the track in one
// transaction; the `Grabbed` row is the track's own history.
async fn grab_track(
    search: &SearchService<'_>,
    storage: &Storage,
    clients: &dyn ClientRouter,
    item: ItemGrab,
    release: &ReleaseView,
    now: Timestamp,
) -> Result<(), ImportError> {
    let target = PushTarget::TrackItem {
        album_id: item.album_id,
        track_id: item.track_id,
    };
    super::push_music_release(search, clients, release, target, now).await?;
    if let Err(err) = super::record_grabbed(storage, item.track_id, &release.title, now).await {
        tracing::warn!(track_id = item.track_id, error = %err, "music item grab could not record the grab on its track; the grab stands");
    }
    Ok(())
}

#[cfg(test)]
mod test {
    use std::path::Path;

    use cider_core::{Album, ReleaseType, Track};

    use super::{HeldChange, HeldNames};

    fn pigs(id: i64) -> Track {
        Track {
            id,
            album_id: 7,
            mb_id: None,
            disc_number: 1,
            track_number: 2,
            title: "Pigs".to_owned(),
            duration_ms: Some(200_000),
        }
    }

    #[test]
    fn a_track_s_held_name_is_noted_when_it_starts_and_when_it_stops_only() {
        let names = HeldNames::default();
        let holder = Path::new("/music/Pink Floyd/Animals (1977)/02 - Pigs.flac");

        let passes = vec![
            names.note_track(&pigs(1), Some(holder)),
            names.note_track(&pigs(1), Some(holder)),
            names.note_track(&pigs(2), None),
            names.note_track(&pigs(1), None),
            names.note_track(&pigs(1), None),
        ];

        assert_eq!(
            vec![
                HeldChange::Started,
                HeldChange::Unchanged,
                HeldChange::Unchanged,
                HeldChange::Stopped,
                HeldChange::Unchanged,
            ],
            passes,
            "a track is noted when its name is first held and when it is free again, never on \
             a pass that changes nothing, and another track's pass leaves it be",
        );
    }

    #[test]
    fn an_album_s_held_names_are_noted_apart_from_a_track_of_the_same_id() {
        let names = HeldNames::default();
        let holder = Path::new("/music/Pink Floyd/Animals (1977)/02 - Pigs.flac");
        let animals = Album {
            id: 1,
            artist_id: 3,
            mb_id: None,
            title: "Animals".to_owned(),
            release_type: ReleaseType::Album,
            released_at: None,
            monitored: true,
            cover_art_url: None,
        };

        let passes = vec![
            names.note_album(&animals, Some(holder)),
            names.note_track(&pigs(1), None),
            names.note_album(&animals, Some(holder)),
            names.note_album(&animals, None),
        ];

        assert_eq!(
            vec![
                HeldChange::Started,
                HeldChange::Unchanged,
                HeldChange::Unchanged,
                HeldChange::Stopped,
            ],
            passes,
            "album 1 starts and stops on its own passes; track 1's free pass is no change of \
             the album's",
        );
    }
}
