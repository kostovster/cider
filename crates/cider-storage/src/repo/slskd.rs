//! One slskd is two rows: the indexer cider searches with and the download
//! client it fetches with, both of kind `soulseek` at one address. No column
//! links them: the address, as it stands before a write, tells them together.

use std::fmt;

use cider_common::base_url::BaseUrl;
use cider_common::crypto::Encryptor;
use cider_core::{ApiKeyCredential, DownloadClientKind, IndexerAuth, TrackerKind};
use sqlx::SqliteConnection;

use crate::error::StorageError;
use crate::pool::Pool;

use super::download_client::{self, DownloadClientRecord, DownloadClientUpdate, NewDownloadClient};
use super::indexer::{self, IndexerRecord, IndexerUpdate, NewIndexer};

/// One of the two rows an slskd is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlskdHalf {
    /// The indexer.
    Source,
    /// The download client.
    Client,
}

impl fmt::Display for SlskdHalf {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Source => "a source",
            Self::Client => "a download client",
        })
    }
}

struct Stored {
    id: i64,
    url: String,
}

/// The stored slskds, told by their address however it is written.
pub struct SlskdAddresses {
    sources: Vec<Stored>,
    clients: Vec<Stored>,
}

impl SlskdAddresses {
    async fn read(conn: &mut SqliteConnection) -> Result<Self, StorageError> {
        let source_kind = TrackerKind::Soulseek.as_str();
        let client_kind = DownloadClientKind::Soulseek.as_str();
        Ok(Self {
            sources: sqlx::query_as!(
                Stored,
                r#"SELECT id AS "id!: i64", url FROM indexers WHERE kind = ?1 ORDER BY id"#,
                source_kind,
            )
            .fetch_all(&mut *conn)
            .await?,
            clients: sqlx::query_as!(
                Stored,
                r#"SELECT id AS "id!: i64", url FROM download_clients WHERE kind = ?1 ORDER BY id"#,
                client_kind,
            )
            .fetch_all(&mut *conn)
            .await?,
        })
    }

    /// The indexer of the slskd at `url`, or `None`.
    #[must_use]
    pub fn source_at(&self, url: &str) -> Option<i64> {
        self.at(SlskdHalf::Source, url)
    }

    /// The download client of the slskd at `url`, or `None`.
    #[must_use]
    pub fn client_at(&self, url: &str) -> Option<i64> {
        self.at(SlskdHalf::Client, url)
    }

    /// Whether an slskd at `url` can be added as a source, with a client to
    /// add beside it or not.
    ///
    /// # Errors
    /// [`StorageError::SlskdTaken`] when it is a source already;
    /// [`StorageError::SlskdWithoutFolder`] when it is no client yet and comes
    /// with none.
    pub fn check_new_source(&self, url: &str, brings_client: bool) -> Result<(), StorageError> {
        self.check_free(SlskdHalf::Source, url)?;
        if brings_client || self.client_at(url).is_some() {
            Ok(())
        } else {
            Err(StorageError::SlskdWithoutFolder)
        }
    }

    /// Whether an slskd at `url` can be added as a download client.
    ///
    /// # Errors
    /// [`StorageError::SlskdTaken`] when it is one already.
    pub fn check_new_client(&self, url: &str) -> Result<(), StorageError> {
        self.check_free(SlskdHalf::Client, url)
    }

    /// Whether the slskd at `from` can move to `to` with each row it has.
    ///
    /// # Errors
    /// [`StorageError::SlskdTaken`] when a row of it would meet another
    /// slskd's of its kind.
    pub fn check_move(&self, from: &str, to: &str) -> Result<(), StorageError> {
        if is_same_address(from, to) {
            return Ok(());
        }
        [SlskdHalf::Source, SlskdHalf::Client]
            .into_iter()
            .filter(|half| self.at(*half, from).is_some())
            .try_for_each(|half| self.check_free(half, to))
    }

    fn check_free(&self, half: SlskdHalf, url: &str) -> Result<(), StorageError> {
        if self.at(half, url).is_none() {
            return Ok(());
        }
        Err(StorageError::SlskdTaken {
            url: url.to_owned(),
            half,
        })
    }

    fn at(&self, half: SlskdHalf, url: &str) -> Option<i64> {
        let rows = match half {
            SlskdHalf::Source => &self.sources,
            SlskdHalf::Client => &self.clients,
        };
        rows.iter()
            .find(|row| is_same_address(&row.url, url))
            .map(|row| row.id)
    }
}

fn is_same_address(a: &str, b: &str) -> bool {
    match (BaseUrl::parse(a), BaseUrl::parse(b)) {
        (Ok(a), Ok(b)) => a.is_same_address(&b),
        _ => a == b,
    }
}

/// What an edit of one of an slskd's rows does to its address and key.
pub struct SharedEdit<'edit> {
    /// The address the row had before the edit.
    pub from: &'edit str,
    /// The address the edit writes, if it writes one.
    pub to: Option<&'edit str>,
    /// The key the edit writes, if it writes one.
    pub key: Option<&'edit str>,
}

/// Carry `edit` of the row `edited` to the slskd's other row, when it has one,
/// on the edit's own transaction and before the edited row is written.
///
/// # Errors
/// [`StorageError::SlskdTaken`] when the new address is another slskd's; any
/// error of the other row's write.
pub async fn carry(
    conn: &mut SqliteConnection,
    encryptor: &Encryptor,
    edited: SlskdHalf,
    edit: SharedEdit<'_>,
    at: i64,
) -> Result<(), StorageError> {
    let addresses = SlskdAddresses::read(conn).await?;
    let to = edit.to.filter(|to| !is_same_address(edit.from, to));
    if let Some(to) = to {
        addresses.check_move(edit.from, to)?;
    }
    if to.is_none() && edit.key.is_none() {
        return Ok(());
    }
    let url = to.map(str::to_owned);
    let key = edit.key.map(str::to_owned);
    match edited {
        SlskdHalf::Source => {
            if let Some(id) = addresses.client_at(edit.from) {
                let update = DownloadClientUpdate {
                    url,
                    password: key,
                    ..DownloadClientUpdate::default()
                };
                download_client::write(conn, encryptor, id, &update, at).await?;
            }
        }
        SlskdHalf::Client => {
            if let Some(id) = addresses.source_at(edit.from) {
                let update = IndexerUpdate {
                    url,
                    auth: key.map(|key| IndexerAuth::ApiKey(ApiKeyCredential::new(key))),
                    ..IndexerUpdate::default()
                };
                indexer::write(conn, encryptor, id, &update, at).await?;
            }
        }
    }
    Ok(())
}

/// The writes that add an slskd as both its rows, and the read that pairs them.
pub struct SlskdRepo<'a> {
    pool: &'a Pool,
    encryptor: &'a Encryptor,
}

impl<'a> SlskdRepo<'a> {
    #[must_use]
    pub const fn new(pool: &'a Pool, encryptor: &'a Encryptor) -> Self {
        Self { pool, encryptor }
    }

    /// Every stored slskd by its address.
    ///
    /// # Errors
    /// Returns [`StorageError::Query`] on a query failure.
    pub async fn addresses(&self) -> Result<SlskdAddresses, StorageError> {
        SlskdAddresses::read(&mut *self.pool.read().acquire().await?).await
    }

    /// Add `source`, and `client` beside it when the slskd is no download
    /// client yet; a client it has is left as it is.
    ///
    /// # Errors
    /// [`StorageError::SlskdTaken`] when the slskd is a source already,
    /// [`StorageError::SlskdWithoutFolder`] when it is no client yet and comes
    /// with none, else a failure of either write; nothing is stored then.
    pub async fn add_source(
        &self,
        source: &NewIndexer,
        client: Option<&NewDownloadClient>,
    ) -> Result<IndexerRecord, StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        let addresses = SlskdAddresses::read(&mut tx).await?;
        addresses.check_new_source(&source.url, client.is_some())?;
        let added = indexer::insert(&mut *tx, self.encryptor, source).await?;
        if let Some(client) = client
            && addresses.client_at(&source.url).is_none()
        {
            download_client::insert(&mut *tx, self.encryptor, client).await?;
        }
        tx.commit().await?;
        Ok(added)
    }

    /// Add `client`, and `source` beside it when the slskd is no source yet; a
    /// source it has is left as it is.
    ///
    /// # Errors
    /// [`StorageError::SlskdTaken`] when the slskd is a client already, else a
    /// failure of either write; nothing is stored then.
    pub async fn add_client(
        &self,
        client: &NewDownloadClient,
        source: &NewIndexer,
    ) -> Result<DownloadClientRecord, StorageError> {
        let mut tx = self.pool.begin_immediate().await?;
        let addresses = SlskdAddresses::read(&mut tx).await?;
        addresses.check_new_client(&client.url)?;
        let added = download_client::insert(&mut *tx, self.encryptor, client).await?;
        if addresses.source_at(&client.url).is_none() {
            indexer::insert(&mut *tx, self.encryptor, source).await?;
        }
        tx.commit().await?;
        Ok(added)
    }
}

#[cfg(test)]
mod test {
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
        ClientVerdict, DownloadClientRecord, DownloadClientUpdate, IndexerRecord, IndexerUpdate,
        Judge, NewDownloadClient, NewIndexer, PathMappingPair, ProbeReport, ProbeVerdict, Prober,
        SitOut, SourceCause,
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
}
