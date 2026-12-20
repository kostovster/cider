#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use cider_common::auth::api_key::GeneratedApiKey;
use cider_core::Role;
use tempfile::TempDir;

use super::ApiKeyRecord;
use crate::pool::contention::hold_write_lock;
use crate::storage::Storage;
use crate::test_util::{TestStorage, storage};

const HMAC_KEY: &[u8] = b"api-key-test-hmac-key";

#[tokio::test]
async fn verify_answers_the_matched_key_and_records_its_use() {
    let (storage, _dir, created, plaintext) = storage_with_key().await;
    let verified = storage
        .api_keys()
        .verify(&plaintext, HMAC_KEY, 7_777)
        .await
        .expect("verify");
    let loaded = storage
        .api_keys()
        .by_id(created.id)
        .await
        .expect("by_id")
        .expect("some");
    let used = ApiKeyRecord {
        last_used_at: Some(7_777),
        ..created
    };
    assert_eq!((Some(used.clone()), used), (verified, loaded));
}

#[tokio::test]
async fn verify_answers_none_for_a_wrong_key() {
    let (storage, _dir, _created, plaintext) = storage_with_key().await;
    let keys = storage.api_keys();
    assert_eq!(
        (None, None),
        (
            keys.verify("ck_not-a-real-key-zzzzzzzzzzzzzzzz", HMAC_KEY, 500)
                .await
                .expect("verify an unknown key"),
            keys.verify(&plaintext, b"a-completely-different-key", 500)
                .await
                .expect("verify under another hmac key"),
        ),
    );
}

#[tokio::test]
async fn verify_inside_the_resolution_window_never_waits_for_the_writer() {
    let (storage, _dir, created, plaintext) = storage_with_key().await;
    let keys = storage.api_keys();
    keys.verify(&plaintext, HMAC_KEY, 1_000)
        .await
        .expect("the first use verifies")
        .expect("the key matches");

    // A long write unit (a scan batch, an import) holds the one writer.
    let verified = hold_write_lock(storage.pool())
        .await
        .answer_without_the_writer(keys.verify(&plaintext, HMAC_KEY, 1_030))
        .await
        .expect("verify");
    assert_eq!(
        Some(ApiKeyRecord {
            last_used_at: Some(1_000),
            ..created
        }),
        verified,
    );
}

#[tokio::test]
async fn verify_rewrites_last_used_at_at_most_once_a_minute() {
    let (storage, _dir, created, plaintext) = storage_with_key().await;
    let keys = storage.api_keys();
    // Only `last_used_at` is compared: verify writes no other column.
    let mut seen = Vec::new();
    for at in [1_000, 1_059, 1_060, 1_061] {
        let matched = keys
            .verify(&plaintext, HMAC_KEY, at)
            .await
            .expect("verify")
            .expect("the key matches");
        let loaded = keys
            .by_id(created.id)
            .await
            .expect("by_id")
            .expect("the key row exists");
        seen.push((matched.last_used_at, loaded.last_used_at));
    }
    assert_eq!(
        vec![
            (Some(1_000), Some(1_000)),
            (Some(1_000), Some(1_000)),
            (Some(1_060), Some(1_060)),
            (Some(1_060), Some(1_060)),
        ],
        seen,
        "a use under a minute after the stored one leaves it",
    );
}

async fn storage_with_key() -> (Storage, TempDir, ApiKeyRecord, String) {
    let TestStorage { storage, dir } = storage().await;
    let user = storage
        .users()
        .create("owner", "h", Role::Admin, 1)
        .await
        .expect("create user");
    let key = GeneratedApiKey::mint(HMAC_KEY);
    let record = storage
        .api_keys()
        .create(user.id, "k", &key.key_hash, &key.prefix, 1)
        .await
        .expect("create");
    (storage, dir, record, key.plaintext.to_string())
}
