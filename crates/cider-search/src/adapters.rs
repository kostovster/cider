//! Builds the indexer and download-client adapters the stored rows describe,
//! and says when a cached one no longer fits its row.

use std::collections::BTreeSet;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash as _, Hasher as _};
use std::sync::Arc;

use cider_common::config::SecretString;
use cider_common::settings_validation::{
    DOWNLOAD_CLIENT_URL_LABEL, EgressPolicy, INDEXER_URL_LABEL,
};
use cider_core::IndexerTimeout;
use cider_download::{
    CategoryWrites, DownloadClient, DownloadClientConfig, DownloadClientId, PathMappings,
    build as build_download,
};
use cider_http::egress::EgressGuard;
use cider_indexers::{
    Grabbable, IndexerCategory, IndexerId, Session, TrackerConfig, build as build_tracker,
    build_grabbable,
};
use cider_storage::{DownloadClientRecord, IndexerRecord};
use serde::Serialize;

use crate::AdapterCache;
use crate::error::SearchServiceError;

// The sit-out skip is no egress guard: an explicit `indexers=` filter bypasses it by design, and a row with no run, such as a private row never probed, is dialled on the first default fan-out, before the health loop's first tick.
pub fn build_indexer(
    record: &IndexerRecord,
    session: Option<Session>,
    policy: &EgressPolicy,
) -> Result<Box<dyn cider_indexers::Indexer>, SearchServiceError> {
    if let Some(reason) = policy.block_reason(&record.url, INDEXER_URL_LABEL) {
        return Err(SearchServiceError::EgressBlocked(reason));
    }
    adapter_of(record, session, policy)
}

fn adapter_of(
    record: &IndexerRecord,
    session: Option<Session>,
    policy: &EgressPolicy,
) -> Result<Box<dyn cider_indexers::Indexer>, SearchServiceError> {
    tracker_config(record, session, policy).and_then(|config| {
        build_tracker(record.kind, config).map_err(SearchServiceError::IndexerBuild)
    })
}

// Built with no session and dropped at once: never cached, so no dial can reach it.
pub fn routing_categories(
    record: &IndexerRecord,
    policy: &EgressPolicy,
) -> Result<BTreeSet<IndexerCategory>, SearchServiceError> {
    adapter_of(record, None, policy).map(|adapter| adapter.supported_categories().clone())
}

/// The adapter config a stored indexer record and its `session` describe, its
/// clients guarded by `policy`.
///
/// # Errors
/// [`SearchServiceError::ParseIndexerUrl`] when the stored URL does not parse.
pub fn tracker_config(
    record: &IndexerRecord,
    session: Option<Session>,
    policy: &EgressPolicy,
) -> Result<TrackerConfig, SearchServiceError> {
    let base_url = url::Url::parse(&record.url).map_err(SearchServiceError::ParseIndexerUrl)?;
    let mut config = TrackerConfig::new(
        IndexerId::new(record.id),
        record.name.clone(),
        base_url,
        EgressGuard::for_policy(policy.clone(), INDEXER_URL_LABEL),
    );
    config.auth = record.auth.clone();
    config.session = session;
    config.categories = record.categories.iter().copied().collect();
    config.timeout = record.timeout_secs.map(IndexerTimeout::duration);
    Ok(config)
}

// Only the cookie-authenticated private trackers implement [`Grabbable`]; a torznab / public-tracker record yields [`None`].
pub fn build_grabbable_indexer(
    record: &IndexerRecord,
    session: Option<Session>,
    policy: &EgressPolicy,
) -> Result<Option<Box<dyn Grabbable>>, SearchServiceError> {
    tracker_config(record, session, policy).and_then(|config| {
        build_grabbable(record.kind, config).map_err(SearchServiceError::IndexerBuild)
    })
}

/// The client configuration a stored download-client record describes, its
/// connections guarded by `policy`.
///
/// # Errors
/// [`SearchServiceError::EgressBlocked`] when `policy` refuses the stored URL;
/// [`SearchServiceError::ParseDownloadClientUrl`] when it does not parse.
pub fn download_client_config(
    record: &DownloadClientRecord,
    policy: &EgressPolicy,
) -> Result<DownloadClientConfig, SearchServiceError> {
    if let Some(reason) = policy.block_reason(&record.url, DOWNLOAD_CLIENT_URL_LABEL) {
        return Err(SearchServiceError::EgressBlocked(reason));
    }
    let url = url::Url::parse(&record.url).map_err(SearchServiceError::ParseDownloadClientUrl)?;
    Ok(DownloadClientConfig {
        id: DownloadClientId::new(record.id),
        name: record.name.clone(),
        url,
        auth_kind: record.auth_kind,
        username: record.username.clone().map(SecretString::new),
        password: record.password.clone().map(SecretString::new),
        category_writes: CategoryWrites::CreateWhenMissing,
        path_mappings: PathMappings::from_pairs(
            record
                .path_mappings
                .iter()
                .map(|pair| (pair.remote.clone(), pair.local.clone())),
        ),
        downloads_dir: record.downloads_dir.clone(),
        egress: EgressGuard::for_policy(policy.clone(), DOWNLOAD_CLIENT_URL_LABEL),
    })
}

fn build_download_client(
    record: &DownloadClientRecord,
    policy: &EgressPolicy,
) -> Result<Box<dyn DownloadClient>, SearchServiceError> {
    let config = download_client_config(record, policy)?;
    Ok(build_download(record.kind, config)?)
}

/// The client `clients` holds for a stored download-client record, built on the
/// first call and again once the record changes.
///
/// # Errors
/// When the client is built: [`SearchServiceError::EgressBlocked`] or
/// [`SearchServiceError::ParseDownloadClientUrl`] for the record, and
/// [`SearchServiceError::Download`] when the adapter refuses its configuration.
pub fn cached_download_client(
    clients: &AdapterCache,
    record: &DownloadClientRecord,
) -> Result<Arc<dyn DownloadClient>, SearchServiceError> {
    clients.download(record.id, download_config_hash(record), |policy| {
        build_download_client(record, policy)
    })
}

// Health-probe columns are excluded (they mutate on every probe and would spuriously invalidate); there is no `updated_at` column to key on by design.
pub fn indexer_config_hash(record: &IndexerRecord, session: Option<&Session>) -> u64 {
    let mut hasher = DefaultHasher::new();
    record.kind.hash(&mut hasher);
    record.url.hash(&mut hasher);
    record.name.hash(&mut hasher);
    hash_serialized(&mut hasher, &record.auth);
    record.categories.hash(&mut hasher);
    record.timeout_secs.hash(&mut hasher);
    hash_serialized(&mut hasher, &session);
    hasher.finish()
}

// Every record field the translator turns into the client, so any edit the
// client would see rebuilds it; the cookie jar inside the cached client is the
// session kept across calls, so it is not hashed.
fn download_config_hash(record: &DownloadClientRecord) -> u64 {
    let mut hasher = DefaultHasher::new();
    record.kind.hash(&mut hasher);
    record.url.hash(&mut hasher);
    record.name.hash(&mut hasher);
    record.auth_kind.hash(&mut hasher);
    record.username.hash(&mut hasher);
    record.password.hash(&mut hasher);
    for pair in &record.path_mappings {
        pair.remote.hash(&mut hasher);
        pair.local.hash(&mut hasher);
    }
    record.downloads_dir.hash(&mut hasher);
    hasher.finish()
}

// A serialization failure contributes nothing rather than panicking; at worst it widens an entry's validity window, acceptable for a cache key that only gates a rebuild.
fn hash_serialized<T: Serialize>(hasher: &mut DefaultHasher, value: &T) {
    if let Ok(bytes) = serde_json::to_vec(value) {
        bytes.hash(hasher);
    }
}

#[cfg(test)]
mod tests;
