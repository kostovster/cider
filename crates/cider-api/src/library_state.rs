//! Unified library-state assembly for the read views.
//!
//! Library-state reads use the cached queue snapshot or a live read, and leave
//! out an unreadable client's downloads instead of failing; only a failed whole
//! read gives an empty downloading set.

use std::collections::{HashMap, HashSet};

use cider_common::error::CiderError;
use cider_core::{GrabTargetKind, LibraryState};
use cider_search::{
    AdapterCache, QueueItemView, QueueSnapshot, QueueStateView, SearchService, SearchServiceError,
};
use cider_storage::Storage;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::acquisition_routes::{episode, movie};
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
    /// A grab is in flight (an open grab whose handle matches an in-flight queue
    /// item).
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

/// How a queue read treats an enabled download client whose queue cannot be read.
#[derive(Debug, Clone, Copy)]
pub(crate) enum QueueRead {
    /// The read fails with that client's error.
    Strict,
    /// That client's downloads are left out, with a warning naming `reader`.
    Degrading { reader: &'static str },
}

impl QueueRead {
    fn accept(self, snapshot: QueueSnapshot) -> Option<Vec<QueueItemView>> {
        match self {
            Self::Strict => snapshot.into_complete(),
            Self::Degrading { .. } => Some(snapshot.into_items()),
        }
    }

    async fn live(
        self,
        service: &SearchService<'_>,
    ) -> Result<Vec<QueueItemView>, SearchServiceError> {
        match self {
            Self::Strict => service.queue().await,
            Self::Degrading { reader } => service.queue_by_client().await.and_then(|queues| {
                queues.warn_unread(reader);
                queues.snapshot().map(QueueSnapshot::into_items)
            }),
        }
    }
}

/// The download queue: the poll loop's fresh snapshot when `read` accepts it,
/// else a live read; empty when no download client is configured.
///
/// # Errors
/// The live read's [`SearchServiceError`].
pub(crate) async fn read_queue(
    storage: &Storage,
    clients: &AdapterCache,
    hub: &EventHub,
    read: QueueRead,
) -> Result<Vec<QueueItemView>, SearchServiceError> {
    let queue = match hub
        .latest_queue_fresh(storage)
        .and_then(|snapshot| read.accept(snapshot))
    {
        Some(items) => Ok(items),
        None => {
            read.live(&SearchService::new(storage, clients.clone()))
                .await
        }
    };
    match queue {
        Err(SearchServiceError::NoDownloadClient) => Ok(Vec::new()),
        queue => queue,
    }
}

// Empty when the read fails, as it does when the egress policy refuses an
// enabled client's URL.
async fn queue_snapshot(
    storage: &Storage,
    clients: &AdapterCache,
    hub: &EventHub,
) -> Vec<QueueItemView> {
    read_queue(
        storage,
        clients,
        hub,
        QueueRead::Degrading {
            reader: "library state",
        },
    )
    .await
    .unwrap_or_else(|err| {
        tracing::debug!(
            error = %err,
            "queue read failed; reading an empty download queue",
        );
        Vec::new()
    })
}

/// The downloads of `queue` in flight, by client-side handle (info-hash),
/// each with its completion fraction in `0.0..=1.0`.
pub(crate) fn in_flight(queue: Vec<QueueItemView>) -> HashMap<String, f32> {
    queue
        .into_iter()
        .filter(|item| is_in_flight(&item.state))
        .map(|item| (item.id, item.progress))
        .collect()
}

/// The downloads in flight, by client-side handle, each with its completion
/// fraction; empty when the queue cannot be read.
pub(crate) async fn in_flight_handles(
    storage: &Storage,
    clients: &AdapterCache,
    hub: &EventHub,
) -> HashMap<String, f32> {
    in_flight(queue_snapshot(storage, clients, hub).await)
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
        Ok(targets
            .into_iter()
            .filter_map(|target| {
                target
                    .external_id
                    .as_ref()
                    .and_then(|handle| handles.get(handle))
                    .map(|&fraction| ((target.kind, target.target_id), fraction))
            })
            .fold(HashMap::new(), |mut best, (key, fraction)| {
                best.entry(key)
                    .and_modify(|seen: &mut f32| *seen = seen.max(fraction))
                    .or_insert(fraction);
                best
            }))
    }
}

/// The library targets downloading now, each with its furthest completion
/// fraction; a queue that cannot be read counts as nothing downloading.
///
/// # Errors
/// [`CiderError`] on an open-grab read failure.
pub(crate) async fn downloading_now(
    storage: &Storage,
    clients: &AdapterCache,
    hub: &EventHub,
) -> Result<HashMap<(GrabTargetKind, i64), f32>, CiderError> {
    downloading_progress(storage, &in_flight_handles(storage, clients, hub).await).await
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
    if handles.is_empty() {
        return Ok(HashSet::new());
    }
    let coverage = storage
        .episode_history()
        .open_grab_coverage_for_series(series_id)
        .await?;
    Ok(coverage
        .into_iter()
        .filter(|row| {
            row.external_id
                .as_ref()
                .is_some_and(|handle| handles.contains_key(handle))
        })
        .map(|row| row.episode_id)
        .collect())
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
    let schedules = movie::schedules(storage, &monitored, &HashSet::new(), now).await?;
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
    #![allow(clippy::expect_used)]
    use std::collections::{BTreeSet, HashMap};

    use cider_common::settings_validation::EgressPolicy;
    use cider_core::{DownloadClientAuthKind, DownloadClientKind, GrabStatus, GrabTargetKind};
    use cider_search::{AdapterCache, QueueItemView, QueueSnapshot, QueueStateView};
    use cider_storage::test_util::{TestStorage, seed_title, storage};
    use cider_storage::{GrabTarget, GrabbedBy, NewDownloadClient, NewGrab, Storage};

    use crate::ws::EventHub;

    use super::{downloading_progress, in_flight_handles, is_in_flight};

    async fn downloading(storage: &Storage, hub: &EventHub) -> HashMap<(GrabTargetKind, i64), f32> {
        let clients = AdapterCache::with_policy(EgressPolicy::new(true));
        let handles = in_flight_handles(storage, &clients, hub).await;
        downloading_progress(storage, &handles)
            .await
            .expect("open grabs read")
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
        storage
            .download_clients()
            .create(&NewDownloadClient {
                downloads_dir: None,
                name: "qbittorrent".to_owned(),
                kind: DownloadClientKind::Qbittorrent,
                url: "http://127.0.0.1:1".to_owned(),
                auth_kind: DownloadClientAuthKind::Password,
                username: Some("admin".to_owned()),
                password: Some("secret".to_owned()),
                path_mappings: Vec::new(),
                enabled: true,
                created_at: 1,
            })
            .await
            .expect("download client");
        open_grab(&storage, "h", 1).await;

        assert_eq!(
            HashMap::new(),
            downloading(&storage, &EventHub::new()).await,
            "a view must not fail because a download client is down",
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
        hub.publish_queue(
            QueueSnapshot::Complete(
                items
                    .into_iter()
                    .map(|(handle, state, _)| queue_item(handle, state))
                    .collect(),
            ),
            storage.grab_mark(),
        );

        assert_eq!(
            BTreeSet::from([1, 2, 3, 4].map(|id| (GrabTargetKind::Movie, id))),
            downloading(&storage, &hub)
                .await
                .into_keys()
                .collect::<BTreeSet<_>>(),
            "queued, downloading, paused and relocating are in flight",
        );
    }

    const HASH: &str = "0123456789abcdef0123456789abcdef01234567";

    async fn qbittorrent_listing(storage: &Storage, hash: &str) -> wiremock::MockServer {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::path("/api/v2/torrents/info"))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                    "hash": hash, "name": "Just.Grabbed", "category": "cider", "progress": 0.01,
                    "state": "downloading", "size": 1000, "downloaded": 10, "dlspeed": 1,
                    "eta": 60, "save_path": "/downloads", "content_path": "/downloads/Just.Grabbed"
                }])),
            )
            .mount(&server)
            .await;
        storage
            .download_clients()
            .create(&NewDownloadClient {
                downloads_dir: None,
                name: "qbittorrent".to_owned(),
                kind: DownloadClientKind::Qbittorrent,
                url: server.uri(),
                auth_kind: DownloadClientAuthKind::Subnet,
                username: None,
                password: None,
                path_mappings: Vec::new(),
                enabled: true,
                created_at: 1,
            })
            .await
            .expect("download client");
        server
    }

    #[tokio::test]
    async fn a_title_grabbed_after_the_snapshot_was_taken_downloads_at_once() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let _client = qbittorrent_listing(&storage, HASH).await;
        let hub = EventHub::new();
        hub.publish_queue(QueueSnapshot::Complete(Vec::new()), storage.grab_mark());

        let registration = storage.grab_registration();
        open_grab(&storage, HASH, 1).await;
        drop(registration);

        assert_eq!(
            vec![(GrabTargetKind::Movie, 1)],
            downloading(&storage, &hub)
                .await
                .into_keys()
                .collect::<Vec<_>>(),
            "the clients are read, since the cached snapshot is older than the grab",
        );
    }

    #[tokio::test]
    async fn a_snapshot_no_grab_followed_is_served_without_asking_the_client() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let client = qbittorrent_listing(&storage, HASH).await;
        let registration = storage.grab_registration();
        open_grab(&storage, "cached", 1).await;
        drop(registration);
        let hub = EventHub::new();
        hub.publish_queue(
            QueueSnapshot::Complete(vec![queue_item("cached", QueueStateView::Downloading)]),
            storage.grab_mark(),
        );

        let served = downloading(&storage, &hub).await;

        assert_eq!(
            (vec![(GrabTargetKind::Movie, 1)], 0),
            (
                served.into_keys().collect::<Vec<_>>(),
                client
                    .received_requests()
                    .await
                    .expect("the stand-in records its requests")
                    .len(),
            ),
            "the cached snapshot answers, and the client is not read",
        );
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
