// The boot inputs an e2e test seeds before ciderd opens its data dir: the
// api-key pepper beside the database, the metadata and webhooks settings
// rows, the operator's api key and a webhook subscriber.

use std::path::Path;

use cider_common::auth::api_key::GeneratedApiKey;
use cider_common::auth::pepper::PEPPER_FILE_NAME;
use cider_core::Role;
use cider_storage::{MetadataSettingsUpdate, NewSubscriber, Storage, WebhooksSettingsUpdate};
use jiff::Timestamp;

const SEEDED_AT: i64 = 978_307_200;

pub async fn seed_boot_inputs(
    storage: &Storage,
    db_path: &Path,
    pepper: &str,
    metadata: &MetadataSettingsUpdate,
) {
    let data_dir = db_path.parent().expect("the database sits in a data dir");
    std::fs::write(data_dir.join(PEPPER_FILE_NAME), pepper).expect("write the api-key pepper");
    storage
        .metadata_settings()
        .put(metadata, SEEDED_AT)
        .await
        .expect("store the metadata settings row");
}

// An admin operator and an api key minted with `hmac`; answers the key.
pub async fn seed_api_key(storage: &Storage, hmac: &str) -> String {
    let user = storage
        .users()
        .create("op", "hash", Role::Admin, 1)
        .await
        .expect("create user");
    let key = GeneratedApiKey::mint(hmac.as_bytes());
    storage
        .api_keys()
        .create(user.id, "e2e", &key.key_hash, &key.prefix, 1)
        .await
        .expect("store api key");
    key.plaintext.to_string()
}

// The webhooks settings row as stored, with the private-egress opt-in the
// loopback mocks need and `edit` applied, written at `at`.
pub async fn allow_private_egress(
    storage: &Storage,
    at: i64,
    edit: impl FnOnce(&mut WebhooksSettingsUpdate),
) {
    let current = storage
        .webhooks_settings()
        .get()
        .await
        .expect("read the seeded webhooks settings row");
    let mut row = WebhooksSettingsUpdate {
        workers: current.workers,
        allow_private: true,
        import_poll_secs: current.import_poll_secs,
        rss_sync_secs: current.rss_sync_secs,
        rss_min_recheck_secs: current.rss_min_recheck_secs,
        episode_sync_horizon_secs: current.episode_sync_horizon_secs,
    };
    edit(&mut row);
    storage
        .webhooks_settings()
        .put(&row, at)
        .await
        .expect("seed webhook settings");
}

pub async fn seed_subscriber(storage: &Storage, name: &str, filter: &str, url: &str, at: i64) {
    storage
        .subscribers()
        .create(&NewSubscriber {
            name: name.to_owned(),
            url: url.to_owned(),
            event_filter: filter.to_owned(),
            bearer: None,
            enabled: true,
            created_at: Timestamp::from_second(at).expect("valid seed time"),
        })
        .await
        .expect("create webhook subscriber");
}

pub fn tmdb_only() -> MetadataSettingsUpdate {
    MetadataSettingsUpdate {
        tmdb_api_key: Some("test-key".to_owned()),
        tmdb_region: "US".to_owned(),
        musicbrainz_user_agent: None,
    }
}

pub fn tmdb_and_musicbrainz() -> MetadataSettingsUpdate {
    MetadataSettingsUpdate {
        tmdb_api_key: Some("test-key".to_owned()),
        tmdb_region: "US".to_owned(),
        musicbrainz_user_agent: Some(
            "cider-e2e/0.0 (+https://example.test; e2e@example.test)".to_owned(),
        ),
    }
}

// No credential on any provider: the state a fresh install is in when the
// operator reaches the wizard's metadata step.
pub fn keyless() -> MetadataSettingsUpdate {
    MetadataSettingsUpdate {
        tmdb_api_key: None,
        tmdb_region: "US".to_owned(),
        musicbrainz_user_agent: None,
    }
}
