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
mod test;
