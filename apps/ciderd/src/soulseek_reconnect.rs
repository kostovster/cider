// Asks a download client whose network session hangs half way through a
// disconnect to reconnect; slskd is the one client that keeps such a session,
// and cider never restarts it.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use cider_core::Health;
use cider_download::{Connection, DownloadClient, DownloadClientId, DownloadError, NetworkSession};
use cider_search::AdapterCache;
use cider_storage::{ClientVerdict, DownloadClientRecord, Storage};
use jiff::{SignedDuration, Timestamp};
use tokio::time::MissedTickBehavior;

const CHECK_EVERY: Duration = Duration::from_mins(1);
// slskd leaves an ordinary disconnect within seconds; a client still read
// disconnecting this long later stays so until it is asked to connect.
const HANG_AFTER: SignedDuration = SignedDuration::from_mins(5);
const KEY_LACKS_ROLE: &str = "slskd refused to reconnect to the Soulseek network: give the API \
                              key cider uses the administrator role in slskd's settings \
                              (web.authentication.api_keys), then Test this client.";

// When each client's unbroken run of `Disconnecting` reads started, or its
// clock last restarted at a reconnect.
#[derive(Debug, Default)]
struct Hangs(HashMap<DownloadClientId, Timestamp>);

impl Hangs {
    // The clock after one tick's reads: only the clients read `Disconnecting`
    // stay on it, and the ones due a reconnect restart at `now`.
    fn after<I>(&self, disconnecting: I, now: Timestamp) -> Verdict
    where
        I: IntoIterator<Item = DownloadClientId>,
    {
        let (due, waiting): (Vec<Run>, Vec<Run>) = disconnecting
            .into_iter()
            .map(|client| Run {
                client,
                since: self.0.get(&client).copied().unwrap_or(now),
            })
            .partition(|run| HANG_AFTER <= now.duration_since(run.since));
        let hangs = waiting
            .iter()
            .map(|run| (run.client, run.since))
            .chain(due.iter().map(|run| (run.client, now)))
            .collect();
        Verdict {
            hangs: Self(hangs),
            due,
        }
    }
}

struct Verdict {
    hangs: Hangs,
    due: Vec<Run>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Run {
    client: DownloadClientId,
    since: Timestamp,
}

struct Watched<'record> {
    record: &'record DownloadClientRecord,
    client: Arc<dyn DownloadClient>,
}

impl Watched<'_> {
    fn session(&self) -> Option<Session<'_>> {
        self.client.network_session().map(|session| Session {
            record: self.record,
            session,
        })
    }
}

struct Session<'client> {
    record: &'client DownloadClientRecord,
    session: &'client dyn NetworkSession,
}

impl Session<'_> {
    const fn id(&self) -> DownloadClientId {
        DownloadClientId::new(self.record.id)
    }
}

/// Read every enabled download client's network session once a minute, forever,
/// and ask one read `Disconnecting` for five minutes to reconnect, at most once
/// per five minutes.
pub async fn run(storage: Storage, cache: AdapterCache) {
    let mut ticker = tokio::time::interval(CHECK_EVERY);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut hangs = Hangs::default();
    loop {
        ticker.tick().await;
        hangs = tick(&storage, &cache, hangs, Timestamp::now()).await;
    }
}

async fn tick(storage: &Storage, cache: &AdapterCache, hangs: Hangs, now: Timestamp) -> Hangs {
    let records = match storage.download_clients().enabled().await {
        Ok(records) => records,
        Err(err) => {
            tracing::warn!(
                error = %err,
                "soulseek reconnect could not list the download clients; retrying next tick"
            );
            return hangs;
        }
    };
    let watched = watched(cache, &records);
    let disconnecting = read_disconnecting(watched.iter().filter_map(Watched::session)).await;
    let verdict = hangs.after(disconnecting.iter().map(Session::id), now);
    for session in &disconnecting {
        if let Some(run) = verdict.due.iter().find(|run| run.client == session.id()) {
            reconnect(storage, session, run.since, now).await;
        }
    }
    verdict.hangs
}

fn watched<'record>(
    cache: &AdapterCache,
    records: &'record [DownloadClientRecord],
) -> Vec<Watched<'record>> {
    records
        .iter()
        .filter_map(
            |record| match cider_search::cached_download_client(cache, record) {
                Ok(client) => Some(Watched { record, client }),
                // The egress loop marks a blocked client, and the routing log names an unbuildable one.
                Err(err) => {
                    tracing::debug!(
                        download_client = %record.name,
                        error = %err,
                        "soulseek reconnect skipped a client it could not build"
                    );
                    None
                }
            },
        )
        .collect()
}

async fn read_disconnecting<'client, I>(sessions: I) -> Vec<Session<'client>>
where
    I: Iterator<Item = Session<'client>>,
{
    let mut disconnecting = Vec::new();
    for session in sessions {
        match session.session.connection().await {
            Ok(Connection::Disconnecting) => disconnecting.push(session),
            Ok(Connection::LoggedIn | Connection::NotLoggedIn) => {}
            Err(err) => tracing::debug!(
                download_client = %session.record.name,
                error = %err,
                "soulseek reconnect could not read a client's network session"
            ),
        }
    }
    disconnecting
}

async fn reconnect(storage: &Storage, session: &Session<'_>, since: Timestamp, now: Timestamp) {
    let record = session.record;
    match session.session.reconnect().await {
        Ok(()) => tracing::warn!(
            download_client_id = record.id,
            download_client = %record.name,
            disconnecting_since = %since,
            "asked slskd to reconnect to the Soulseek network"
        ),
        Err(err @ DownloadError::AuthFailed { .. }) => {
            note_refusal(storage, record, &err, now).await;
        }
        Err(err) => tracing::warn!(
            download_client_id = record.id,
            download_client = %record.name,
            disconnecting_since = %since,
            error = %err,
            "slskd did not take the reconnect; asking again after another five minutes"
        ),
    }
}

async fn note_refusal(
    storage: &Storage,
    record: &DownloadClientRecord,
    err: &DownloadError,
    now: Timestamp,
) {
    // Writing an unchanged refusal again would only move `last_health_check_at`.
    if refusal_already_stored(record) {
        tracing::debug!(
            download_client = %record.name,
            error = %err,
            "slskd refused the reconnect again; the client already says why"
        );
        return;
    }
    tracing::warn!(
        download_client_id = record.id,
        download_client = %record.name,
        error = %err,
        "slskd refused to reconnect: the API key cider uses lacks slskd's administrator role"
    );
    // slskd still serves its queue, so nothing but a Test shows it was let in.
    let verdict = ClientVerdict::Faulty {
        reason: KEY_LACKS_ROLE.to_owned(),
    };
    if let Err(write) = storage
        .download_clients()
        .update_health(record.id, &verdict, now.as_second())
        .await
    {
        tracing::warn!(
            download_client_id = record.id,
            error = %write,
            "soulseek reconnect could not store slskd's refusal on the client"
        );
    }
}

fn refusal_already_stored(record: &DownloadClientRecord) -> bool {
    record.health == Some(Health::Unhealthy) && record.last_error.as_deref() == Some(KEY_LACKS_ROLE)
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use cider_common::settings_validation::EgressPolicy;
    use cider_core::{DownloadClientAuthKind, DownloadClientKind, Health};
    use cider_download::DownloadClientId;
    use cider_search::AdapterCache;
    use cider_storage::test_util::{TestStorage, storage};
    use cider_storage::{NewDownloadClient, Storage};
    use jiff::{SignedDuration, Timestamp};
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    use super::{Hangs, KEY_LACKS_ROLE, tick};

    const START: i64 = 1_800_000_000;
    const KEY: &str = "k";

    #[test]
    fn a_hang_is_judged_from_the_first_of_an_unbroken_run_of_disconnecting_reads() {
        let one: &[i64] = &[1];
        let none: &[i64] = &[];
        let both: &[i64] = &[1, 2];
        assert_eq!(
            vec![
                // Read Disconnecting throughout: a reconnect at 5:00, then a
                // window later.
                vec![vec![], vec![], vec![1], vec![], vec![1]],
                // Logged in, or a failed read, at 2:00 restarts the clock at 3:00.
                vec![vec![], vec![], vec![], vec![], vec![1]],
                // A client not read this tick drops out, the other keeps its run.
                vec![vec![], vec![], vec![2], vec![1, 2]],
            ],
            vec![
                due_per_tick(&[(0, one), (299, one), (300, one), (360, one), (600, one)]),
                due_per_tick(&[(0, one), (120, none), (180, one), (420, one), (480, one)]),
                due_per_tick(&[(0, both), (120, &[2]), (300, both), (600, both)]),
            ],
        );
    }

    #[tokio::test]
    async fn a_client_read_disconnecting_for_five_minutes_is_asked_to_reconnect_once() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let slskd = slskd_answering("Disconnecting", false, false).await;
        mount_reconnect(&slskd, 200, 1).await;
        seed(&storage, slskd_row(&slskd.uri(), true)).await;

        ticks(&storage, &[0, 4, 5, 6]).await;
    }

    #[tokio::test]
    async fn a_plain_disconnected_slskd_is_never_asked_to_reconnect() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let slskd = slskd_answering("Disconnected", false, false).await;
        mount_reconnect(&slskd, 200, 0).await;
        seed(&storage, slskd_row(&slskd.uri(), true)).await;

        ticks(&storage, &(0..=30).collect::<Vec<i64>>()).await;
    }

    #[tokio::test]
    async fn a_refused_reconnect_is_said_on_the_client_row_with_what_to_change() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let slskd = slskd_answering("Disconnecting", false, false).await;
        mount_reconnect(&slskd, 403, 2).await;
        let id = seed(&storage, slskd_row(&slskd.uri(), true)).await;
        let cache = AdapterCache::with_policy(EgressPolicy::new(true));

        let hangs = tick(&storage, &cache, Hangs::default(), at(0)).await;
        let hangs = tick(&storage, &cache, hangs, at(300)).await;
        let first = stored_health(&storage, id).await;
        tick(&storage, &cache, hangs, at(600)).await;
        let second = stored_health(&storage, id).await;

        let refused = (
            Some(Health::Unhealthy),
            Some(KEY_LACKS_ROLE.to_owned()),
            Some(at(300).as_second()),
        );
        assert_eq!((refused.clone(), refused), (first, second));
    }

    #[tokio::test]
    async fn a_client_without_a_network_session_or_disabled_is_never_dialled() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let server = MockServer::start().await;
        seed(
            &storage,
            NewDownloadClient {
                kind: DownloadClientKind::Qbittorrent,
                auth_kind: DownloadClientAuthKind::Subnet,
                password: None,
                downloads_dir: None,
                ..slskd_row(&server.uri(), true)
            },
        )
        .await;
        seed(&storage, slskd_row(&server.uri(), false)).await;

        ticks(&storage, &(0..=10).collect::<Vec<i64>>()).await;

        assert_eq!(
            0,
            server
                .received_requests()
                .await
                .expect("the mock server records requests")
                .len(),
            "neither client is asked anything"
        );
    }

    fn at(second: i64) -> Timestamp {
        Timestamp::from_second(START).expect("the start instant")
            + SignedDuration::from_secs(second)
    }

    fn due_per_tick(ticks: &[(i64, &[i64])]) -> Vec<Vec<i64>> {
        ticks
            .iter()
            .scan(Hangs::default(), |hangs, (second, read)| {
                let verdict =
                    hangs.after(read.iter().copied().map(DownloadClientId::new), at(*second));
                *hangs = verdict.hangs;
                Some(verdict.due.iter().map(|run| run.client.row()).collect())
            })
            .collect()
    }

    async fn ticks(storage: &Storage, minutes: &[i64]) {
        let cache = AdapterCache::with_policy(EgressPolicy::new(true));
        let mut hangs = Hangs::default();
        for minute in minutes {
            hangs = tick(storage, &cache, hangs, at(minute * 60)).await;
        }
    }

    // slskd 0.26's application state, cut to its `server` object.
    async fn slskd_answering(state: &str, connected: bool, logged_in: bool) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v0/application"))
            .and(header("x-api-key", KEY))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "server": {"state": state, "isConnected": connected, "isLoggedIn": logged_in},
            })))
            .mount(&server)
            .await;
        server
    }

    // slskd's `PUT /api/v0/server` reads only the key: no body, no content type.
    async fn mount_reconnect(server: &MockServer, status: u16, times: u64) {
        Mock::given(method("PUT"))
            .and(path("/api/v0/server"))
            .and(header("x-api-key", KEY))
            .and(|request: &Request| {
                request.body.is_empty() && !request.headers.contains_key("content-type")
            })
            .respond_with(ResponseTemplate::new(status))
            .expect(times)
            .mount(server)
            .await;
    }

    fn slskd_row(url: &str, enabled: bool) -> NewDownloadClient {
        NewDownloadClient {
            name: "slskd".to_owned(),
            kind: DownloadClientKind::Soulseek,
            url: url.to_owned(),
            auth_kind: DownloadClientAuthKind::ApiKey,
            username: None,
            password: Some(KEY.to_owned()),
            path_mappings: Vec::new(),
            downloads_dir: Some("/downloads".to_owned()),
            enabled,
            created_at: 1,
        }
    }

    async fn stored_health(
        storage: &Storage,
        id: i64,
    ) -> (Option<Health>, Option<String>, Option<i64>) {
        let record = storage
            .download_clients()
            .by_id(id)
            .await
            .expect("the row reads")
            .expect("the row is stored");
        (
            record.health,
            record.last_error,
            record.last_health_check_at,
        )
    }

    async fn seed(storage: &Storage, row: NewDownloadClient) -> i64 {
        storage
            .download_clients()
            .create(&row)
            .await
            .expect("the client is stored")
            .id
    }
}
