//! One slskd added on either route: the other half made of the half asked for,
//! and accepted only by its own route's checks.

use cider_common::error::CiderError;
use cider_core::{DownloadClientAuthKind, DownloadClientKind, IndexerAuth, TrackerKind};
use cider_storage::{NewDownloadClient, NewIndexer};

use crate::config_routes::view::{AuthInput, CreateDownloadClientRequest, CreateIndexerRequest};
use crate::config_routes::{download_clients, indexers};
use crate::state::WebhookPolicy;

// What the web's own Add indexer sends.
const SOURCE_PRIORITY: i64 = 1;

/// The download client an slskd added as `source` is too, its finished
/// downloads in `downloads_dir`.
///
/// # Errors
/// What `POST /api/download-clients` would refuse of it.
pub fn client_of(
    source: &NewIndexer,
    downloads_dir: String,
    policy: &WebhookPolicy,
) -> Result<NewDownloadClient, CiderError> {
    let key = match &source.auth {
        IndexerAuth::ApiKey(credential) => Some(credential.key().to_owned()),
        _ => None,
    };
    download_clients::validate_create(
        CreateDownloadClientRequest {
            name: source.name.clone(),
            kind: DownloadClientKind::Soulseek.as_str().to_owned(),
            url: source.url.clone(),
            auth_kind: DownloadClientAuthKind::ApiKey.as_str().to_owned(),
            username: None,
            password: key,
            downloads_dir: Some(downloads_dir),
            path_mappings: Vec::new(),
            enabled: source.enabled,
        },
        policy,
        source.created_at,
    )
}

/// The indexer an slskd added as `client` is too.
///
/// # Errors
/// What `POST /api/indexers` would refuse of it.
pub fn source_of(
    client: &NewDownloadClient,
    policy: &WebhookPolicy,
) -> Result<NewIndexer, CiderError> {
    indexers::validate_create(
        CreateIndexerRequest {
            name: client.name.clone(),
            kind: TrackerKind::Soulseek.as_str().to_owned(),
            url: client.url.clone(),
            auth: AuthInput::ApiKey {
                key: client.password.clone().unwrap_or_default(),
            },
            categories: Vec::new(),
            enabled: client.enabled,
            priority: SOURCE_PRIORITY,
            timeout_secs: None,
            downloads_dir: None,
        },
        policy,
        client.created_at,
    )
}
