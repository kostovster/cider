pub mod auto_unmonitor;
pub mod engine;
pub mod import_loop;
pub mod query;
pub mod shared;
#[cfg(test)]
pub mod shared_download;
pub mod strategy;
#[cfg(test)]
pub mod test_support;
mod wake;

pub use cider_search::{ClientRouter, StoredClients};
#[cfg(test)]
pub use shared::test::{ClientList, ListedClient};
pub use shared::{
    ClaimedGrab, EnabledClient, LoopClaim, MUSIC_TRANSPORTS, VIDEO_TRANSPORTS,
    enabled_download_clients, enabled_video_clients, loop_claim, map_push_error, map_search_error,
    remove_imported_from_client, run_detached, settled_queue,
};
pub use wake::SearchWakes;
