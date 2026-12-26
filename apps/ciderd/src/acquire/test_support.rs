use std::time::Duration;

use cider_common::settings_validation::EgressPolicy;
use cider_core::DownloadClientKind;
use cider_events::{BusConfig, EventBus};
use cider_search::AdapterCache;
use cider_storage::{GrabTarget, NewGrab, Storage, test_util};
use jiff::SignedDuration;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const REMOVE_PATH: &str = "/api/v2/torrents/delete";
const INFO_HASH: &str = "0123456789abcdef0123456789abcdef01234567";

// The tests' fixtures are wiremock servers on `127.0.0.1`, which the
// fail-closed default egress policy refuses, so their cache carries the
// operator's opt-in explicitly.
pub fn dialling_cache() -> AdapterCache {
    AdapterCache::with_policy(EgressPolicy::new(true))
}

pub const fn no_throttle() -> SignedDuration {
    SignedDuration::ZERO
}

// No subscriber: the bus only satisfies the collaborator constructors.
pub fn quiet_bus() -> (EventBus, tokio::task::JoinHandle<()>) {
    EventBus::start(BusConfig::default(), Vec::new()).expect("event bus")
}

// The torrent of a title's open grab, on a qBittorrent of its own.
pub struct TorrentUnderWay(MockServer);

impl TorrentUnderWay {
    // `removal` is what the client answers when asked to remove it.
    pub async fn grabbed_for(
        storage: &Storage,
        title: GrabTarget,
        removal: ResponseTemplate,
    ) -> Self {
        let qbit = MockServer::builder().start().await;
        Mock::given(method("POST"))
            .and(path(REMOVE_PATH))
            .respond_with(removal)
            .mount(&qbit)
            .await;
        let client = storage
            .download_clients()
            .create(&test_util::new_download_client(
                "qbit",
                DownloadClientKind::Qbittorrent,
                &qbit.uri(),
            ))
            .await
            .expect("the client")
            .id;
        storage
            .grab_history()
            .insert(&NewGrab {
                download_client: client,
                external_id: Some(INFO_HASH.to_owned()),
                media_target: Some(title),
                ..test_util::new_grab("rid-under-way", "Under Way", 1)
            })
            .await
            .expect("the open grab");
        Self(qbit)
    }

    // Returns once the client was asked to remove the torrent with its files.
    pub async fn is_removed_with_its_files(&self) {
        let removal = format!("hashes={INFO_HASH}&deleteFiles=true");
        tokio::time::timeout(Duration::from_secs(20), async {
            while self.removals().await != [removal.as_str()] {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the client is asked to remove the torrent with its files");
    }

    async fn removals(&self) -> Vec<String> {
        self.0
            .received_requests()
            .await
            .expect("the requests are recorded")
            .iter()
            .filter(|request| request.url.path() == REMOVE_PATH)
            .map(|request| String::from_utf8_lossy(&request.body).into_owned())
            .collect()
    }
}
