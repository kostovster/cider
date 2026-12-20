//! The import loop every media leg runs: once per import-poll interval it
//! imports each enabled client's completed downloads, one client's failure
//! isolated from the others, and tells open lists about the titles it changed.

use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use cider_core::MediaType;
use cider_download::DownloadClient;
use cider_events::LibraryPublisher;
use cider_import::ImportError;
use cider_storage::{Storage, WebhooksSettings};

use super::EnabledClient;

/// One media leg's import: where its downloads come from and how one client's
/// completed downloads import.
#[async_trait]
pub trait ImportLeg: Send + Sync {
    /// The library whose titles the leg's imports change.
    const MEDIA: MediaType;
    /// The leg's name in its log lines.
    const LABEL: &'static str;
    /// What the leg carries from one tick to the next.
    type Carry: Default + Send;

    /// The storage the loop reads its cadence from.
    fn storage(&self) -> &Storage;

    /// The enabled clients the leg imports from.
    async fn clients(&self) -> Result<Vec<EnabledClient>, ImportError>;

    /// Import client `client_id`'s completed downloads, answering the ids of the
    /// titles that changed.
    async fn import_client(
        &self,
        client_id: i64,
        client: &dyn DownloadClient,
        carry: &mut Self::Carry,
    ) -> Result<BTreeSet<i64>, ImportError>;
}

/// Run `leg`'s import every import-poll interval, forever, telling `library`
/// about each title a tick changed.
pub async fn run<L>(leg: L, library: Arc<dyn LibraryPublisher>)
where
    L: ImportLeg,
{
    let (leg, library) = (&leg, library.as_ref());
    crate::reload::every(
        || crate::reload::webhooks(leg.storage()),
        |settings: &WebhooksSettings| settings.import_poll_secs.duration(),
        L::Carry::default(),
        move |_settings: WebhooksSettings, mut carry: L::Carry| async move {
            match tick(leg, &mut carry).await {
                Ok(changed) => {
                    crate::library_publisher::publish_changed(library, L::MEDIA, &changed);
                }
                Err(err) => {
                    tracing::warn!(error = %err, "{} import loop tick failed; retrying next interval", L::LABEL);
                }
            }
            carry
        },
    )
    .await;
}

async fn tick<L>(leg: &L, carry: &mut L::Carry) -> Result<BTreeSet<i64>, ImportError>
where
    L: ImportLeg,
{
    let mut changed = BTreeSet::new();
    for EnabledClient {
        id: client_id,
        client,
        ..
    } in leg.clients().await?
    {
        match leg.import_client(client_id, client.as_ref(), carry).await {
            Ok(more) => changed.extend(more),
            Err(err) => tracing::warn!(
                client_id,
                error = %err,
                "{} import: one client's tick failed; continuing with the others",
                L::LABEL,
            ),
        }
    }
    Ok(changed)
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use std::collections::BTreeSet;
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::Duration;

    use async_trait::async_trait;
    use cider_core::MediaType;
    use cider_download::{DownloadClient, DownloadClientKind};
    use cider_events::{LibraryChange, LibraryChangeAction, LibraryPublisher};
    use cider_import::ImportError;
    use cider_storage::test_util::{TestStorage, storage};
    use cider_storage::{Storage, StorageError};
    use cider_test_support::FakeDownloadClient;

    use super::{ImportLeg, run, tick};
    use crate::acquire::EnabledClient;
    use crate::library_publisher::test::RecordingLibrary;

    // A leg over the client ids it is given; each import records the client and
    // the tick count it was handed, and answers the client's id times ten.
    struct FakeLeg {
        storage: Storage,
        client_ids: Vec<i64>,
        failing: Vec<i64>,
        list_fails: bool,
        imports: Arc<Mutex<Vec<(i64, u32)>>>,
    }

    impl FakeLeg {
        fn over(storage: &Storage, client_ids: Vec<i64>) -> Self {
            Self {
                storage: storage.clone(),
                client_ids,
                failing: Vec::new(),
                list_fails: false,
                imports: Arc::default(),
            }
        }

        fn imports(&self) -> Vec<(i64, u32)> {
            recorded(&self.imports)
        }
    }

    fn recorded(imports: &Mutex<Vec<(i64, u32)>>) -> Vec<(i64, u32)> {
        imports
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    #[async_trait]
    impl ImportLeg for FakeLeg {
        const MEDIA: MediaType = MediaType::Movies;
        const LABEL: &'static str = "fake";
        type Carry = u32;

        fn storage(&self) -> &Storage {
            &self.storage
        }

        async fn clients(&self) -> Result<Vec<EnabledClient>, ImportError> {
            if self.list_fails {
                return Err(ImportError::Storage(StorageError::MalformedData(
                    "the client list".to_owned(),
                )));
            }
            Ok(self
                .client_ids
                .iter()
                .map(|id| EnabledClient {
                    id: *id,
                    kind: DownloadClientKind::Qbittorrent,
                    client: Arc::new(FakeDownloadClient::new()),
                })
                .collect())
        }

        async fn import_client(
            &self,
            client_id: i64,
            _client: &dyn DownloadClient,
            ticks: &mut u32,
        ) -> Result<BTreeSet<i64>, ImportError> {
            self.imports
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((client_id, *ticks));
            *ticks += 1;
            if self.failing.contains(&client_id) {
                return Err(ImportError::Storage(StorageError::MalformedData(
                    "one client's queue".to_owned(),
                )));
            }
            Ok(BTreeSet::from([client_id * 10]))
        }
    }

    #[tokio::test]
    async fn one_client_failing_leaves_the_others_importing() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let leg = FakeLeg {
            failing: vec![2],
            ..FakeLeg::over(&storage, vec![1, 2, 3])
        };

        let changed = tick(&leg, &mut 0).await.expect("the tick runs");

        assert_eq!(
            (BTreeSet::from([10, 30]), vec![(1, 0), (2, 1), (3, 2)]),
            (changed, leg.imports()),
            "a failed client is logged and the clients after it still import",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_client_list_that_cannot_be_read_fails_the_tick() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let leg = FakeLeg {
            list_fails: true,
            ..FakeLeg::over(&storage, vec![1])
        };

        let ticked = tick(&leg, &mut 0).await;

        assert!(
            matches!(ticked, Err(ImportError::Storage(_))) && leg.imports().is_empty(),
            "no client imports when the list cannot be read, and the tick fails",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn each_tick_publishes_what_it_changed_and_carries_its_state_to_the_next() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let leg = FakeLeg::over(&storage, vec![4]);
        let imports = Arc::clone(&leg.imports);
        let library = Arc::new(RecordingLibrary::default());
        let publisher: Arc<dyn LibraryPublisher> = Arc::<RecordingLibrary>::clone(&library);
        tokio::time::pause();

        let running = tokio::spawn(run(leg, publisher));
        tokio::time::timeout(Duration::from_hours(1), async {
            while recorded(&imports).len() < 2 {
                // A short step keeps the next timer well before the pool's
                // acquire deadline while the loop reads its cadence row.
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the loop ticks twice");
        running.abort();
        tokio::time::resume();

        assert_eq!(
            (
                vec![(4, 0), (4, 1)],
                LibraryChange::new(MediaType::Movies, LibraryChangeAction::Changed, 40),
            ),
            (recorded(&imports)[..2].to_vec(), library.told()[0]),
            "the second tick gets the state the first left, and a changed title is told \
             to open lists",
        );
        storage.close().await;
    }
}
