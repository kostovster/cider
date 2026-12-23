//! Unified library-state assembly for the read views.
//!
//! Library-state reads take what the queue poll last read of each download
//! client and never ask one; a client that does not answer is left out.

use std::collections::{HashMap, HashSet};
use std::hash::Hash;

use cider_common::error::CiderError;
use cider_core::{GrabTargetKind, LibraryState};
use cider_search::QueueStateView;
use cider_storage::{EpisodeGrabCoverage, Storage};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::acquisition_routes::{episode, movie};
use crate::client_queues::ClientQueues;
use crate::music_routes::view as music_view;
use crate::ws::EventHub;

/// The unified per-title library state on the wire.
///
/// The cider-api projection of `cider_core::LibraryState`: cider-core carries no
/// `utoipa` dependency, so the OpenAPI-facing enum lives here, schema-aliased to
/// `LibraryState` so the generated component and its TypeScript union are named
/// for the domain type they mirror. Serializes to the identical snake_case wire
/// values (`downloading` / `missing` / `upcoming` / `available`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(as = LibraryState)]
pub enum LibraryStateView {
    /// An open grab is in flight: its client lists it so, or has not been read
    /// since the grab.
    Downloading,
    /// A monitored, aired/released, file-less child is wanted right now.
    Missing,
    /// Nothing wanted or downloading, but a monitored future item exists.
    Upcoming,
    /// Every monitored child has files and nothing is pending.
    Available,
}

impl From<LibraryState> for LibraryStateView {
    fn from(state: LibraryState) -> Self {
        match state {
            LibraryState::Downloading => Self::Downloading,
            LibraryState::Missing => Self::Missing,
            LibraryState::Upcoming => Self::Upcoming,
            LibraryState::Available => Self::Available,
        }
    }
}

/// What was downloading when the download clients were last read, a grab made
/// since included at `0.0`. Reading it asks no client. The default is nothing
/// downloading.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct InFlight {
    // By client-side handle. A title or an episode downloads while the handle of
    // its open grab is among them.
    handles: HashMap<String, f32>,
    titles: HashMap<(GrabTargetKind, i64), f32>,
}

impl InFlight {
    /// What is downloading; a client that does not answer counts as downloading
    /// nothing.
    ///
    /// # Errors
    /// [`CiderError`] on an open-grab read failure.
    pub(crate) async fn read(storage: &Storage, hub: &EventHub) -> Result<Self, CiderError> {
        Self::listed(storage, &hub.client_queues()).await
    }

    /// What is downloading, or `None` while an enabled client does not answer,
    /// for a reader that must not take its downloads for none.
    ///
    /// # Errors
    /// [`CiderError`] on an open-grab read failure.
    pub(crate) async fn known(
        storage: &Storage,
        hub: &EventHub,
    ) -> Result<Option<Self>, CiderError> {
        let queues = hub.client_queues();
        if queues.misses_a_client() {
            Ok(None)
        } else {
            Self::listed(storage, &queues).await.map(Some)
        }
    }

    async fn listed(storage: &Storage, queues: &ClientQueues) -> Result<Self, CiderError> {
        let handles = in_flight(storage, queues).await?;
        let titles = downloading_progress(storage, &handles).await?;
        Ok(Self { handles, titles })
    }

    /// Whether title `id` of `kind` is downloading.
    pub(crate) fn has(&self, kind: GrabTargetKind, id: i64) -> bool {
        self.titles.contains_key(&(kind, id))
    }

    /// The highest completion fraction, in `0.0..=1.0`, among the downloads of
    /// title `id` of `kind`; `None` when it has none.
    pub(crate) fn progress(&self, kind: GrabTargetKind, id: i64) -> Option<f32> {
        self.titles.get(&(kind, id)).copied()
    }

    /// The titles downloading, each with its highest completion fraction.
    pub(crate) const fn titles(&self) -> &HashMap<(GrabTargetKind, i64), f32> {
        &self.titles
    }

    /// The albums downloading.
    pub(crate) fn albums(&self) -> HashSet<i64> {
        self.titles
            .keys()
            .filter(|(kind, _id)| *kind == GrabTargetKind::Album)
            .map(|(_kind, id)| *id)
            .collect()
    }

    /// The artists an album of which is downloading.
    ///
    /// # Errors
    /// [`CiderError`] on a storage failure.
    pub(crate) async fn artists(&self, storage: &Storage) -> Result<HashSet<i64>, CiderError> {
        let albums: Vec<i64> = self.albums().into_iter().collect();
        Ok(storage
            .albums()
            .artists_for(&albums)
            .await?
            .into_values()
            .collect())
    }

    /// The episodes of `series_id` downloading.
    ///
    /// # Errors
    /// [`CiderError`] on an open-grab-coverage read failure.
    pub(crate) async fn episodes_of(
        &self,
        storage: &Storage,
        series_id: i64,
    ) -> Result<HashSet<i64>, CiderError> {
        Ok(self
            .covered(storage, series_id)
            .await?
            .into_iter()
            .map(|(covered, _fraction)| covered.episode_id)
            .collect())
    }

    /// The episodes of any of `series` downloading.
    ///
    /// # Errors
    /// [`CiderError`] on an open-grab-coverage read failure.
    pub(crate) async fn episodes_among(
        &self,
        storage: &Storage,
        series: &[i64],
    ) -> Result<HashSet<i64>, CiderError> {
        let mut episodes = HashSet::new();
        for &id in series {
            if self.has(GrabTargetKind::Series, id) {
                episodes.extend(self.episodes_of(storage, id).await?);
            }
        }
        Ok(episodes)
    }

    /// The seasons of `series_id` an episode of which is downloading, by number,
    /// each with the highest fraction among those downloads. A download that
    /// records no episode is of no season.
    ///
    /// # Errors
    /// [`CiderError`] on an open-grab-coverage read failure.
    pub(crate) async fn seasons_of(
        &self,
        storage: &Storage,
        series_id: i64,
    ) -> Result<HashMap<u16, f32>, CiderError> {
        Ok(furthest(
            self.covered(storage, series_id)
                .await?
                .into_iter()
                .map(|(covered, fraction)| (covered.season_number, fraction)),
        ))
    }

    async fn covered(
        &self,
        storage: &Storage,
        series_id: i64,
    ) -> Result<Vec<(EpisodeGrabCoverage, f32)>, CiderError> {
        covered_in_flight(storage, &self.handles, series_id).await
    }
}

// Relocating is a byte-complete move about to import: still work to land.
const fn is_in_flight(state: &QueueStateView) -> bool {
    matches!(
        state,
        QueueStateView::Queued
            | QueueStateView::Downloading
            | QueueStateView::Paused
            | QueueStateView::Relocating
    )
}

/// The downloads in flight as the clients were last read, by client-side
/// handle, each with its completion fraction in `0.0..=1.0`; one grabbed since
/// counts at `0.0`. It asks no client, and leaves out one that does not answer.
///
/// # Errors
/// [`CiderError`] on an open-grab read failure.
pub(crate) async fn in_flight_handles(
    storage: &Storage,
    hub: &EventHub,
) -> Result<HashMap<String, f32>, CiderError> {
    in_flight(storage, &hub.client_queues()).await
}

async fn in_flight(
    storage: &Storage,
    queues: &ClientQueues,
) -> Result<HashMap<String, f32>, CiderError> {
    let just_grabbed = storage
        .grab_history()
        .open_downloads()
        .await?
        .into_iter()
        .filter(|download| queues.awaits(download))
        .map(|download| (download.external_id, 0.0));
    Ok(just_grabbed
        .chain(
            queues
                .items()
                .unwrap_or_default()
                .into_iter()
                .filter(|item| is_in_flight(&item.state))
                .map(|item| (item.id, item.progress)),
        )
        .collect())
}

/// The library targets downloading now, keyed by `(kind, target_id)`: an
/// open typed grab whose handle is in `handles`, with the highest fraction
/// among its downloads.
///
/// # Errors
/// [`CiderError`] on an open-grab read failure.
pub(crate) async fn downloading_progress(
    storage: &Storage,
    handles: &HashMap<String, f32>,
) -> Result<HashMap<(GrabTargetKind, i64), f32>, CiderError> {
    if handles.is_empty() {
        Ok(HashMap::new())
    } else {
        let targets = storage.grab_history().open_grab_targets().await?;
        Ok(furthest(targets.into_iter().filter_map(|target| {
            target
                .external_id
                .as_ref()
                .and_then(|handle| handles.get(handle))
                .map(|&fraction| ((target.kind, target.target_id), fraction))
        })))
    }
}

fn furthest<Key>(downloads: impl Iterator<Item = (Key, f32)>) -> HashMap<Key, f32>
where
    Key: Eq + Hash,
{
    downloads.fold(HashMap::new(), |mut best, (key, fraction)| {
        best.entry(key)
            .and_modify(|seen: &mut f32| *seen = seen.max(fraction))
            .or_insert(fraction);
        best
    })
}

/// The library targets downloading now: an open typed grab whose handle is in
/// `handles`, keyed by `(kind, target_id)`.
///
/// # Errors
/// [`CiderError`] on an open-grab read failure (a local persistence fault, not a
/// download-client one).
pub(crate) async fn downloading_targets(
    storage: &Storage,
    handles: &HashMap<String, f32>,
) -> Result<HashSet<(GrabTargetKind, i64)>, CiderError> {
    Ok(downloading_progress(storage, handles)
        .await?
        .into_keys()
        .collect())
}

/// The episode ids of `series_id` currently downloading — an episode whose open
/// `Grabbed` grab's handle is in flight.
///
/// # Errors
/// [`CiderError`] on an open-grab-coverage read failure.
pub(crate) async fn downloading_episode_ids(
    storage: &Storage,
    handles: &HashMap<String, f32>,
    series_id: i64,
) -> Result<HashSet<i64>, CiderError> {
    Ok(covered_in_flight(storage, handles, series_id)
        .await?
        .into_iter()
        .map(|(covered, _fraction)| covered.episode_id)
        .collect())
}

async fn covered_in_flight(
    storage: &Storage,
    handles: &HashMap<String, f32>,
    series_id: i64,
) -> Result<Vec<(EpisodeGrabCoverage, f32)>, CiderError> {
    if handles.is_empty() {
        return Ok(Vec::new());
    }
    let coverage = storage
        .episode_history()
        .open_grab_coverage_for_series(series_id)
        .await?;
    Ok(coverage
        .into_iter()
        .filter_map(|covered| {
            let fraction = *handles.get(covered.external_id.as_ref()?)?;
            Some((covered, fraction))
        })
        .collect())
}

/// The episodes of `series` downloading now; `downloading` holds the titles
/// that are.
///
/// # Errors
/// [`CiderError`] on an open-grab-coverage read failure.
pub(crate) async fn downloading_episodes(
    storage: &Storage,
    handles: &HashMap<String, f32>,
    downloading: &HashSet<(GrabTargetKind, i64)>,
    series: &[i64],
) -> Result<HashSet<i64>, CiderError> {
    let mut episodes = HashSet::new();
    for &id in series {
        if downloading.contains(&(GrabTargetKind::Series, id)) {
            episodes.extend(downloading_episode_ids(storage, handles, id).await?);
        }
    }
    Ok(episodes)
}

/// Which of `titles` cider still searches for at `now`: a monitored movie with
/// no file or sought in a better copy, a series missing an aired monitored
/// episode or seeking a better copy of one, and a monitored album that is not
/// whole on disk. A title the library no longer holds is not among them.
///
/// # Errors
/// [`CiderError`] on a storage failure.
pub(crate) async fn still_wanted(
    storage: &Storage,
    titles: &[(GrabTargetKind, i64)],
    now: Timestamp,
) -> Result<HashSet<(GrabTargetKind, i64)>, CiderError> {
    let of = |wanted| {
        titles
            .iter()
            .filter(move |(kind, _id)| *kind == wanted)
            .map(|(_kind, id)| *id)
            .collect::<Vec<i64>>()
    };
    let movies = wanted_movies(storage, &of(GrabTargetKind::Movie), now).await?;
    let series = wanted_series(storage, &of(GrabTargetKind::Series), now).await?;
    let albums = wanted_albums(storage, &of(GrabTargetKind::Album), now).await?;
    Ok(movies
        .into_iter()
        .map(|id| (GrabTargetKind::Movie, id))
        .chain(series.into_iter().map(|id| (GrabTargetKind::Series, id)))
        .chain(albums.into_iter().map(|id| (GrabTargetKind::Album, id)))
        .collect())
}

async fn wanted_movies(
    storage: &Storage,
    ids: &[i64],
    now: Timestamp,
) -> Result<Vec<i64>, CiderError> {
    let mut monitored = Vec::new();
    for id in ids {
        monitored.extend(
            storage
                .movies()
                .by_id(*id)
                .await?
                .filter(|tracked| tracked.movie.monitored),
        );
    }
    let schedules = movie::schedules(storage, &monitored, &InFlight::default(), now).await?;
    Ok(monitored
        .iter()
        .filter(|tracked| {
            tracked.last_imported_at.is_none()
                || schedules
                    .get(&tracked.movie.id)
                    .is_some_and(|schedule| schedule.seeks_better_copy)
        })
        .map(|tracked| tracked.movie.id)
        .collect())
}

async fn wanted_series(
    storage: &Storage,
    ids: &[i64],
    now: Timestamp,
) -> Result<Vec<i64>, CiderError> {
    let counts = storage
        .episodes()
        .monitored_counts_for_series(ids, &HashSet::new(), now.as_second())
        .await?;
    let mut wanted = Vec::new();
    for (id, counts) in counts {
        let is_wanted = 0 < counts.aired_missing_count || {
            let episodes = storage.episodes().by_series_with_file_presence(id).await?;
            episode::wants_better_copy(storage, id, &episodes, now).await?
        };
        if is_wanted {
            wanted.push(id);
        }
    }
    Ok(wanted)
}

async fn wanted_albums(
    storage: &Storage,
    ids: &[i64],
    now: Timestamp,
) -> Result<Vec<i64>, CiderError> {
    let facets = storage.albums().list_track_facets_for_albums(ids).await?;
    let mut wanted = Vec::new();
    for id in ids {
        let Some(album) = storage.albums().by_id(*id).await? else {
            continue;
        };
        let facets = facets.get(id).copied().unwrap_or_default();
        let state = music_view::album_library_state(&album, facets, false, now);
        if album.monitored && state != LibraryState::Available {
            wanted.push(*id);
        }
    }
    Ok(wanted)
}

#[cfg(test)]
mod test {
    use std::collections::{BTreeSet, HashMap};

    use cider_core::{DownloadClientKind, GrabStatus, GrabTargetKind};
    use cider_search::{QueueItemView, QueueStateView};
    use cider_storage::test_util::{TestStorage, new_download_client, seed_title, storage};
    use cider_storage::{GrabTarget, GrabbedBy, NewGrab, Storage};

    use crate::client_queues::ClientQueue;
    use crate::ws::EventHub;

    use super::{InFlight, is_in_flight};

    async fn downloading(storage: &Storage, hub: &EventHub) -> HashMap<(GrabTargetKind, i64), f32> {
        InFlight::read(storage, hub)
            .await
            .expect("open grabs read")
            .titles
    }

    async fn store_client(storage: &Storage) -> i64 {
        storage
            .download_clients()
            .create(&new_download_client(
                "qbittorrent",
                DownloadClientKind::Qbittorrent,
                "http://127.0.0.1:1",
            ))
            .await
            .expect("download client")
            .id
    }

    async fn answer(storage: &Storage, hub: &EventHub, items: Vec<QueueItemView>) {
        let newest_grab = storage
            .grab_history()
            .newest_id()
            .await
            .expect("the newest grab");
        hub.publish_client_queue(1, ClientQueue::Answered { items, newest_grab });
    }

    async fn open_grab(storage: &Storage, handle: &str, movie_id: i64) {
        let target = GrabTarget {
            kind: GrabTargetKind::Movie,
            id: movie_id,
        };
        seed_title(storage, target).await;
        storage
            .grab_history()
            .insert(&NewGrab {
                release_id: format!("release-{handle}"),
                title: format!("Release.{handle}.1080p"),
                indexer: None,
                download_client: 1,
                external_id: Some(handle.to_owned()),
                target: None,
                media_target: Some(target),
                by: GrabbedBy::Cider,
                status: GrabStatus::Grabbed,
                grabbed_at: 2,
            })
            .await
            .expect("grab");
    }

    fn queue_item(id: &str, state: QueueStateView) -> QueueItemView {
        QueueItemView {
            id: id.to_owned(),
            client_id: 1,
            name: id.to_owned(),
            client: "qbittorrent".to_owned(),
            category: "movies".to_owned(),
            progress: 0.4,
            state,
            size_bytes: 1000,
            downloaded_bytes: 400,
            speed_bytes_per_sec: 0,
            eta_secs: None,
            save_path: "/dl".to_owned(),
            movie_id: None,
            series_id: None,
            poster_url: None,
            album_id: None,
            artist_id: None,
            title: None,
            artist: None,
        }
    }

    #[tokio::test]
    async fn a_download_client_that_is_down_reads_as_nothing_downloading() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let client = store_client(&storage).await;
        open_grab(&storage, "h", 1).await;
        let hub = EventHub::new();
        hub.publish_client_queue(client, ClientQueue::Unread);

        assert_eq!(
            (HashMap::new(), None),
            (
                downloading(&storage, &hub).await,
                InFlight::known(&storage, &hub)
                    .await
                    .expect("open grabs read"),
            ),
            "a view must not fail because a download client is down, and a reader that must \
             know its downloads is told they are unknown",
        );
    }

    #[tokio::test]
    async fn an_open_grab_downloads_while_its_queue_item_is_in_flight() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let hub = EventHub::new();
        let items = [
            ("queued", QueueStateView::Queued, 1),
            ("downloading", QueueStateView::Downloading, 2),
            ("paused", QueueStateView::Paused, 3),
            ("relocating", QueueStateView::Relocating, 4),
            ("completed", QueueStateView::Completed, 5),
            ("removed", QueueStateView::Removed, 6),
        ];
        for (handle, _, movie_id) in &items {
            open_grab(&storage, handle, *movie_id).await;
        }
        let queue = items
            .into_iter()
            .map(|(handle, state, _)| queue_item(handle, state))
            .collect();
        answer(&storage, &hub, queue).await;

        assert_eq!(
            BTreeSet::from([1, 2, 3, 4].map(|id| (GrabTargetKind::Movie, id))),
            downloading(&storage, &hub)
                .await
                .into_keys()
                .collect::<BTreeSet<_>>(),
            "queued, downloading, paused and relocating are in flight",
        );
    }

    #[tokio::test]
    async fn a_title_grabbed_after_its_client_was_read_downloads_until_an_answer_lacks_it() {
        let TestStorage { storage, dir: _dir } = storage().await;
        store_client(&storage).await;
        let hub = EventHub::new();
        answer(&storage, &hub, Vec::new()).await;

        open_grab(&storage, "just-grabbed", 1).await;
        let at_once = downloading(&storage, &hub).await;
        answer(
            &storage,
            &hub,
            vec![queue_item("just-grabbed", QueueStateView::Downloading)],
        )
        .await;
        let listed = downloading(&storage, &hub).await;
        answer(&storage, &hub, Vec::new()).await;
        let gone = downloading(&storage, &hub).await;

        let movie = (GrabTargetKind::Movie, 1);
        assert_eq!(
            [
                HashMap::from([(movie, 0.0)]),
                HashMap::from([(movie, 0.4)]),
                HashMap::new(),
            ],
            [at_once, listed, gone],
        );
    }

    #[tokio::test]
    async fn a_download_already_done_when_it_was_first_read_is_not_downloading() {
        let TestStorage { storage, dir: _dir } = storage().await;
        store_client(&storage).await;
        let hub = EventHub::new();
        // The client had it before its grab was recorded.
        answer(
            &storage,
            &hub,
            vec![queue_item("quick", QueueStateView::Completed)],
        )
        .await;
        open_grab(&storage, "quick", 1).await;

        assert_eq!(HashMap::new(), downloading(&storage, &hub).await);
    }

    #[test]
    fn in_flight_states_are_queued_downloading_paused_relocating() {
        assert_eq!(
            [true, true, true, true, false, false, false],
            [
                is_in_flight(&QueueStateView::Queued),
                is_in_flight(&QueueStateView::Downloading),
                is_in_flight(&QueueStateView::Paused),
                is_in_flight(&QueueStateView::Relocating),
                is_in_flight(&QueueStateView::Completed),
                is_in_flight(&QueueStateView::Removed),
                is_in_flight(&QueueStateView::Errored {
                    reason: "x".to_owned(),
                    cause: cider_search::ErrorCause::Unspecified,
                }),
            ],
        );
    }
}
