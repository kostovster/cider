//! `DownloadClient` trait + the download-client adapters.
//!
//! The [`DownloadClient`] trait (and its value types) is the uniform
//! interface every download client implements. Orchestrators depend on
//! `dyn DownloadClient` and obtain one from [`build`] for a
//! [`DownloadClientKind`]: qBittorrent, Soulseek (slskd), SABnzbd or NZBGet.
//! [`nzb`] reads an NZB's files and trims it to some of them.

mod client;
mod confine;
mod endpoint;
mod factory;
mod finished_output;
mod http_client;
// Its items read by path (`nzb::Nzb`, `nzb::Unreadable`); a bare `Unreadable`
// at the crate root would not say what does not read.
pub mod nzb;
mod nzbget;
mod path_mapping;
mod qbittorrent;
mod sabnzbd;
mod soulseek;

pub use cider_core::{DownloadClientAuthKind, DownloadClientKind, ReleaseUrlKind};

#[cfg(feature = "test-util")]
pub use client::TransferOutcome;
pub use client::{
    CIDER_CATEGORY, Connection, CopyFault, DownloadClient, DownloadClientExt, DownloadClientId,
    DownloadError, DownloadHandle, EnqueueRequest, FileSelection, NetworkSession, QueueItem,
    QueueState, ReleaseUrl, TransferFailures, WantedFiles, WrongService,
};
pub use endpoint::ClientEndpoint;
pub use factory::{CategoryWrites, DownloadClientConfig, build};
pub use finished_output::{FinishedOutput, KeptFiles, ProtectedPaths};
pub use path_mapping::{PathMapping, PathMappings};
pub use qbittorrent::{QbitAuth, QbitClient};
pub use soulseek::{AlbumFolder, PeerFile, is_bare_name, is_soulseek_handle};
