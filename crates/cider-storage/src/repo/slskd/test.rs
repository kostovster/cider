#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use std::time::Duration;

use cider_core::{
    ApiKeyCredential, DownloadClientAuthKind, DownloadClientKind, IndexerAuth, IndexerTimeout,
    TrackerKind,
};
use sqlx::Row as _;

use crate::error::StorageError;
use crate::pool::contention::run_against_a_held_write_lock;
use crate::repo::{
    ClientVerdict, DownloadClientRecord, DownloadClientUpdate, IndexerRecord, IndexerUpdate, Judge,
    NewDownloadClient, NewIndexer, PathMappingPair, ProbeReport, ProbeVerdict, Prober, SitOut,
    SourceCause,
};
use crate::storage::Storage;
use crate::test_util::{self, TestStorage, storage};

use super::SlskdHalf;

const HERE: &str = "http://127.0.0.1:5030";
const MOVED: &str = "http://192.168.1.20:5030";
const KEY: &str = "MARK_first_slskd_key";
const NEW_KEY: &str = "MARK_second_slskd_key";
const NOW: i64 = 1_000_000;

fn api_key(key: &str) -> IndexerAuth {
    IndexerAuth::ApiKey(ApiKeyCredential::new(key.to_owned()))
}

fn source(url: &str, key: &str) -> NewIndexer {
    NewIndexer {
        auth: api_key(key),
        timeout_secs: Some(IndexerTimeout::MAX),
        ..test_util::new_indexer("slskd searches", TrackerKind::Soulseek, url, &[])
    }
}

fn client(url: &str, key: &str) -> NewDownloadClient {
    NewDownloadClient {
        auth_kind: DownloadClientAuthKind::ApiKey,
        password: Some(key.to_owned()),
        downloads_dir: Some("/downloads".to_owned()),
        path_mappings: vec![PathMappingPair {
            remote: "/downloads".to_owned(),
            local: "/srv/downloads".to_owned(),
        }],
        ..test_util::new_download_client("slskd fetches", DownloadClientKind::Soulseek, url)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Pair {
    source: IndexerRecord,
    client: DownloadClientRecord,
}

impl Pair {
    // Both rows as an slskd stored before cider paired them, each a row of its own insert.
    async fn stored(storage: &Storage) -> Self {
        let source = storage
            .indexers()
            .create(&source(HERE, KEY))
            .await
            .expect("the source");
        let client = storage
            .download_clients()
            .create(&client(HERE, KEY))
            .await
            .expect("the client");
        Self { source, client }.read(storage).await
    }

    async fn read(&self, storage: &Storage) -> Self {
        Self {
            source: storage
                .indexers()
                .by_id(self.source.id)
                .await
                .expect("the source reads")
                .expect("the source"),
            client: storage
                .download_clients()
                .by_id(self.client.id)
                .await
                .expect("the client reads")
                .expect("the client"),
        }
    }

    // The source refused by its site and the client faulty, as an slskd whose key went bad.
    async fn failing(&self, storage: &Storage) -> Self {
        storage
            .sit_outs()
            .note_probe(&ProbeReport {
                indexer_id: self.source.id,
                probed_at: NOW - 60,
                by: Prober::Loop,
                judge: Judge::Probe,
                duration: Duration::from_millis(10),
                verdict: ProbeVerdict::Failed {
                    cause: SourceCause::AuthRefused,
                    reason: "slskd refused the key".to_owned(),
                },
            })
            .await
            .expect("the source's run");
        storage
            .download_clients()
            .update_health(
                self.client.id,
                &ClientVerdict::Faulty {
                    reason: "slskd refused to reconnect".to_owned(),
                },
                NOW - 60,
            )
            .await
            .expect("the client's fault");
        self.read(storage).await
    }

    fn due(&self) -> Option<i64> {
        self.source.sit_out.as_ref().map(SitOut::until)
    }
}

async fn blobs(storage: &Storage) -> (Vec<u8>, Vec<u8>) {
    let row = sqlx::query(
        "SELECT i.auth_secret_enc AS source, c.password_enc AS client
               FROM indexers i, download_clients c",
    )
    .fetch_one(storage.pool().read())
    .await
    .expect("the stored blobs");
    (row.get("source"), row.get("client"))
}

#[derive(Debug, Clone, Copy)]
enum Through {
    Source,
    Client,
}

async fn move_and_rekey(
    storage: &Storage,
    pair: &Pair,
    through: Through,
) -> Result<(), StorageError> {
    match through {
        Through::Source => {
            let update = IndexerUpdate {
                url: Some(MOVED.to_owned()),
                auth: Some(api_key(NEW_KEY)),
                ..IndexerUpdate::default()
            };
            storage
                .indexers()
                .update(pair.source.id, &update, NOW)
                .await
                .map(drop)
        }
        Through::Client => {
            let update = DownloadClientUpdate {
                url: Some(MOVED.to_owned()),
                password: Some(NEW_KEY.to_owned()),
                ..DownloadClientUpdate::default()
            };
            storage
                .download_clients()
                .update(pair.client.id, &update, NOW)
                .await
                .map(drop)
        }
    }
}

#[tokio::test]
async fn an_edit_through_either_row_leaves_both_exactly_alike() {
    let mut left = Vec::new();
    for through in [Through::Source, Through::Client] {
        let TestStorage { storage, dir: _dir } = storage().await;
        let before = Pair::stored(&storage).await.failing(&storage).await;

        move_and_rekey(&storage, &before, through)
            .await
            .expect("the edit");

        let after = before.read(&storage).await;
        assert_eq!(
            Pair {
                source: IndexerRecord {
                    url: MOVED.to_owned(),
                    auth: api_key(NEW_KEY),
                    sit_out: after.source.sit_out.clone(),
                    ..before.source.clone()
                },
                client: DownloadClientRecord {
                    url: MOVED.to_owned(),
                    password: Some(NEW_KEY.to_owned()),
                    last_health_check_at: None,
                    health: None,
                    last_error: None,
                    unread_since: None,
                    ..before.client.clone()
                },
            },
            after,
            "{through:?}: only the address, the key and what was found there change",
        );
        assert_eq!(
            (Some(NOW), true),
            (after.due(), Some(NOW) < before.due()),
            "{through:?}: the source's run is due at once",
        );
        left.push(after);
    }
    assert_eq!(
        left[0], left[1],
        "the row changed through its pair owes what the one changed directly owes",
    );
}

#[tokio::test]
async fn an_edit_of_neither_address_nor_key_writes_the_other_row_nothing() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let before = Pair::stored(&storage).await.failing(&storage).await;
    let stored_blobs = blobs(&storage).await;

    storage
        .indexers()
        .update(
            before.source.id,
            &IndexerUpdate {
                name: Some("renamed".to_owned()),
                url: Some(HERE.to_owned()),
                enabled: Some(false),
                ..IndexerUpdate::default()
            },
            NOW,
        )
        .await
        .expect("the source's edit");
    storage
        .download_clients()
        .update(
            before.client.id,
            &DownloadClientUpdate {
                downloads_dir: Some("/elsewhere".to_owned()),
                url: Some(format!("{HERE}/")),
                ..DownloadClientUpdate::default()
            },
            NOW,
        )
        .await
        .expect("the client's edit");

    let after = before.read(&storage).await;
    assert_eq!(
        IndexerRecord {
            name: "renamed".to_owned(),
            enabled: false,
            ..before.source.clone()
        },
        after.source,
    );
    assert_eq!(
        (true, Some("/elsewhere"), format!("{HERE}/")),
        (
            after.client.enabled,
            after.client.downloads_dir.as_deref(),
            after.client.url.clone()
        ),
        "another spelling of the address moves nothing",
    );
    assert_eq!(
        stored_blobs,
        blobs(&storage).await,
        "each keeps the key it stored, to the byte",
    );
}

#[tokio::test]
async fn a_new_key_is_encrypted_for_each_row_on_its_own() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let pair = Pair::stored(&storage).await;

    move_and_rekey(&storage, &pair, Through::Client)
        .await
        .expect("the edit");

    let (source, client) = blobs(&storage).await;
    assert_ne!(source, client, "no blob is copied from row to row");
    for blob in [source, client] {
        assert!(
            !blob
                .windows(NEW_KEY.len())
                .any(|window| window == NEW_KEY.as_bytes()),
            "the key is stored encrypted",
        );
    }
}

#[tokio::test]
async fn the_same_key_typed_again_finds_the_client_as_it_was() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let before = Pair::stored(&storage).await.failing(&storage).await;

    storage
        .indexers()
        .update(
            before.source.id,
            &IndexerUpdate {
                auth: Some(api_key(KEY)),
                ..IndexerUpdate::default()
            },
            NOW,
        )
        .await
        .expect("the edit");

    assert_eq!(before, before.read(&storage).await);
}

#[tokio::test]
async fn an_address_that_would_meet_another_slskd_moves_neither_row() {
    // What stands at the other address, and which row the edit goes through.
    for (other, through, taken) in [
        (SlskdHalf::Source, Through::Source, SlskdHalf::Source),
        (SlskdHalf::Source, Through::Client, SlskdHalf::Source),
        (SlskdHalf::Client, Through::Source, SlskdHalf::Client),
        (SlskdHalf::Client, Through::Client, SlskdHalf::Client),
    ] {
        let TestStorage { storage, dir: _dir } = storage().await;
        let before = Pair::stored(&storage).await;
        match other {
            SlskdHalf::Source => storage
                .indexers()
                .create(&source(MOVED, KEY))
                .await
                .map(drop),
            SlskdHalf::Client => storage
                .download_clients()
                .create(&client(MOVED, KEY))
                .await
                .map(drop),
        }
        .expect("the other slskd");

        let refused = match through {
            Through::Source => storage
                .indexers()
                .update(
                    before.source.id,
                    &IndexerUpdate {
                        url: Some(MOVED.to_owned()),
                        ..IndexerUpdate::default()
                    },
                    NOW,
                )
                .await
                .map(drop),
            Through::Client => storage
                .download_clients()
                .update(
                    before.client.id,
                    &DownloadClientUpdate {
                        url: Some(MOVED.to_owned()),
                        ..DownloadClientUpdate::default()
                    },
                    NOW,
                )
                .await
                .map(drop),
        };

        assert!(
            matches!(&refused, Err(StorageError::SlskdTaken { half, .. }) if *half == taken),
            "{other:?} through {through:?}: {refused:?}",
        );
        assert_eq!(before, before.read(&storage).await, "nothing is written");
    }
}

#[tokio::test]
async fn two_lone_rows_become_one_slskd_once_their_addresses_meet() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let lone_source = storage
        .indexers()
        .create(&source(HERE, KEY))
        .await
        .expect("a source");
    let lone_client = storage
        .download_clients()
        .create(&client(MOVED, NEW_KEY))
        .await
        .expect("a client");

    storage
        .indexers()
        .update(
            lone_source.id,
            &IndexerUpdate {
                url: Some(format!("{MOVED}/")),
                ..IndexerUpdate::default()
            },
            NOW,
        )
        .await
        .expect("the source moves");

    let addresses = storage.slskd().addresses().await.expect("the addresses");
    assert_eq!(
        (Some(lone_source.id), Some(lone_client.id), None, None),
        (
            addresses.source_at(MOVED),
            addresses.client_at(MOVED),
            addresses.source_at(HERE),
            addresses.client_at(HERE),
        ),
    );
}

#[tokio::test]
async fn an_slskd_without_a_folder_or_one_already_added_stores_nothing() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let slskd = storage.slskd();

    let no_folder = slskd.add_source(&source(HERE, KEY), None).await;
    slskd
        .add_client(&client(HERE, KEY), &source(HERE, KEY))
        .await
        .expect("an slskd is added");
    let twice = slskd
        .add_client(&client(HERE, NEW_KEY), &source(HERE, NEW_KEY))
        .await;
    let again = slskd
        .add_source(&source(HERE, NEW_KEY), Some(&client(HERE, NEW_KEY)))
        .await;

    assert!(
        matches!(
            (&no_folder, &twice, &again),
            (
                Err(StorageError::SlskdWithoutFolder),
                Err(StorageError::SlskdTaken {
                    half: SlskdHalf::Client,
                    ..
                }),
                Err(StorageError::SlskdTaken {
                    half: SlskdHalf::Source,
                    ..
                }),
            )
        ),
        "{no_folder:?}, {twice:?}, {again:?}",
    );
    let sources = storage.indexers().list().await.expect("the sources");
    let clients = storage
        .download_clients()
        .list()
        .await
        .expect("the clients");
    assert_eq!(
        (vec![api_key(KEY)], vec![Some(KEY.to_owned())]),
        (
            sources.into_iter().map(|source| source.auth).collect(),
            clients.into_iter().map(|client| client.password).collect(),
        ),
    );
}

#[tokio::test]
async fn an_slskd_s_writes_wait_for_the_writer_and_ask_it_only_once() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let pair = Pair::stored(&storage).await;

    run_against_a_held_write_lock(
        storage.pool(),
        move_and_rekey(&storage, &pair, Through::Source),
    )
    .await;
    run_against_a_held_write_lock(
        storage.pool(),
        storage
            .slskd()
            .add_client(&client(HERE, KEY), &source(HERE, KEY)),
    )
    .await;

    assert_eq!(
        2,
        storage.indexers().list().await.expect("the sources").len()
    );
}
