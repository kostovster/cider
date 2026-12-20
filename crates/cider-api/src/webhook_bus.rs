//! The one seam that turns stored webhook subscriber rows into the delivery
//! bus's live subscriber list.
//!
//! Both the boot build (`apps/ciderd`'s composition root) and every post-write
//! refresh run through here, so a rebuilt list can never disagree with the one
//! the process started on. The filter takes the live
//! [`EgressPolicy`] cell rather than a boot-time copy of its value, so a
//! rebuild after `PUT /api/webhooks-settings` re-admits (or re-rejects) private
//! targets under the opt-in the operator has right now.

use cider_common::settings_validation::EgressPolicy;
use cider_events::{BearerToken, EventBus, SafeWebhookUrl, Subscriber, WebhookUrlError};
use cider_storage::{Storage, StorageError, SubscriberRecord};

// Loopback / link-local / cloud-metadata literals are rejected regardless of the opt-in.
fn parse_under(url: &str, allow_private: bool) -> Result<SafeWebhookUrl, WebhookUrlError> {
    if allow_private {
        SafeWebhookUrl::parse_allowing_private(url)
    } else {
        SafeWebhookUrl::parse(url)
    }
}

/// Map a stored subscriber row onto a delivery-ready [`Subscriber`].
///
/// Re-validates the stored URL through the webhook SSRF guard, so a row written
/// under a wider opt-in than the one in force no longer maps.
///
/// # Errors
/// Returns [`WebhookUrlError`] when the stored URL fails the guard.
pub(crate) fn subscriber_from_record(
    record: &SubscriberRecord,
    allow_private: bool,
) -> Result<Subscriber, WebhookUrlError> {
    parse_under(&record.url, allow_private).map(|url| {
        Subscriber::new(
            record.name.clone(),
            url,
            record.bearer.clone().map(BearerToken::new),
            vec![record.event_filter.clone()],
        )
    })
}

/// The delivery-ready subscriber set the bus should be running: every enabled
/// stored row whose URL passes the guard under `egress`'s current opt-in.
///
/// A row that fails validation is skipped with a warning rather than failing the
/// whole build, so one bad row never stops delivery to the rest.
///
/// # Errors
/// Returns [`StorageError`] when the subscriber rows cannot be read.
pub async fn live_subscribers(
    storage: &Storage,
    egress: &EgressPolicy,
) -> Result<Vec<Subscriber>, StorageError> {
    let allow_private = egress.allow_private();
    storage.subscribers().list().await.map(|records| {
        records
            .into_iter()
            .filter(|record| record.enabled)
            .filter_map(|record| {
                let name = record.name;
                parse_under(&record.url, allow_private)
                    .map(|url| {
                        Subscriber::new(
                            name.clone(),
                            url,
                            record.bearer.map(BearerToken::new),
                            vec![record.event_filter],
                        )
                    })
                    .map_err(|err| {
                        tracing::warn!(
                            subscriber = %name,
                            error = %err,
                            "skipping stored webhook subscriber with an invalid URL",
                        );
                    })
                    .ok()
            })
            .collect()
    })
}

/// Rebuild the running bus's subscriber list from storage.
///
/// Call this only once the row write being reacted to has committed, so a failed
/// write never changes the live list. A rebuild that cannot read storage leaves
/// the live list untouched and logs at error rather than failing the write's
/// response. Use [`refresh_subscribers_fail_closed`] instead when the change
/// being applied *withdraws* egress consent.
pub async fn refresh_subscribers(storage: &Storage, egress: &EgressPolicy, bus: &EventBus) {
    // The guard spans the read and the swap so two concurrent refreshes cannot
    // interleave into the older snapshot landing last.
    let _serialized = bus.refresh_guard().await;
    match live_subscribers(storage, egress).await {
        Ok(subscribers) => bus.replace_subscribers(&subscribers),
        Err(err) => tracing::error!(
            error = %err,
            "webhook row committed but the delivery-bus rebuild could not read storage; \
             the live subscriber list stays as it was until the next webhook write",
        ),
    }
}

/// Rebuild the live list after a policy change that *narrowed* what egress is
/// permitted, failing closed if the rebuild cannot read storage.
///
/// On a read failure this instead re-validates the registrations the bus already
/// holds against the new policy and drops every one it now refuses, which needs
/// no storage at all, and only then logs.
pub async fn refresh_subscribers_fail_closed(
    storage: &Storage,
    egress: &EgressPolicy,
    bus: &EventBus,
) {
    let _serialized = bus.refresh_guard().await;
    match live_subscribers(storage, egress).await {
        Ok(subscribers) => bus.replace_subscribers(&subscribers),
        Err(err) => {
            let allow_private = egress.allow_private();
            bus.retain_subscribers(&|subscriber| {
                parse_under(subscriber.url.as_str(), allow_private).is_ok()
            });
            tracing::error!(
                error = %err,
                "the private-egress opt-in narrowed but the delivery-bus rebuild could not read \
                 storage; dropped every live subscriber the new policy refuses instead of leaving \
                 them delivering",
            );
        }
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used)]
    use cider_common::settings_validation::EgressPolicy;
    use cider_storage::test_util::{TestStorage, storage};
    use cider_storage::{NewSubscriber, Storage, SubscriberRecord};
    use jiff::Timestamp;
    use tempfile::TempDir;

    use super::{live_subscribers, subscriber_from_record};

    const PUBLIC_URL: &str = "https://hooks.example.com/cider";
    const PRIVATE_URL: &str = "http://192.168.1.10/hook";
    const LOOPBACK_URL: &str = "http://127.0.0.1:9000/hook";

    fn record(name: &str, url: &str) -> SubscriberRecord {
        SubscriberRecord {
            id: 1,
            name: name.to_owned(),
            url: url.to_owned(),
            event_filter: "cider.media.*".to_owned(),
            bearer: None,
            enabled: true,
            created_at: Timestamp::from_second(100).expect("a fixed seed timestamp is valid"),
        }
    }

    async fn storage_with(rows: &[(&str, &str, bool)]) -> (Storage, TempDir) {
        let TestStorage { storage, dir } = storage().await;
        for (name, url, enabled) in rows {
            storage
                .subscribers()
                .create(&NewSubscriber {
                    name: (*name).to_owned(),
                    url: (*url).to_owned(),
                    event_filter: "cider.media.*".to_owned(),
                    bearer: None,
                    enabled: *enabled,
                    created_at: Timestamp::now(),
                })
                .await
                .expect("create subscriber");
        }
        (storage, dir)
    }

    fn names(subscribers: &[cider_events::Subscriber]) -> Vec<String> {
        subscribers
            .iter()
            .map(|subscriber| subscriber.name.clone())
            .collect()
    }

    #[test]
    fn subscriber_from_public_url_is_kept() {
        let subscriber =
            subscriber_from_record(&record("ops", PUBLIC_URL), false).expect("public row maps");
        assert_eq!("ops", subscriber.name);
        assert_eq!(PUBLIC_URL, subscriber.url.as_str());
        assert_eq!(vec!["cider.media.*".to_owned()], subscriber.event_patterns);
    }

    #[test]
    fn subscriber_with_bearer_carries_the_token() {
        let mut row = record("ops", PUBLIC_URL);
        row.bearer = Some("secret-token".to_owned());
        let subscriber = subscriber_from_record(&row, false).expect("subscriber maps");
        assert!(
            subscriber.bearer.is_some(),
            "the stored bearer is threaded through",
        );
    }

    #[test]
    fn loopback_url_is_rejected_regardless_of_allow_private() {
        assert!(
            subscriber_from_record(&record("local", LOOPBACK_URL), false).is_err(),
            "loopback rejected under default-deny",
        );
        assert!(
            subscriber_from_record(&record("local", LOOPBACK_URL), true).is_err(),
            "loopback rejected even with the private opt-in on",
        );
    }

    #[test]
    fn private_url_is_gated_on_allow_private() {
        let row = record("lan", PRIVATE_URL);
        assert!(
            subscriber_from_record(&row, false).is_err(),
            "private target rejected when allow_private is false",
        );
        assert_eq!(
            PRIVATE_URL,
            subscriber_from_record(&row, true)
                .expect("private target accepted when allow_private is true")
                .url
                .as_str(),
        );
    }

    #[test]
    fn malformed_url_is_rejected() {
        assert!(
            subscriber_from_record(&record("bad", "not a url"), true).is_err(),
            "a malformed URL is rejected",
        );
        assert!(
            subscriber_from_record(&record("ftp", "ftp://host/x"), true).is_err(),
            "a non-http scheme is rejected",
        );
    }

    #[tokio::test]
    async fn keeps_only_enabled_rows_with_a_deliverable_url() {
        let (storage, _dir) = storage_with(&[
            ("ops", PUBLIC_URL, true),
            ("off", "https://hooks.example.com/off", false),
            ("bad", "not a url", true),
        ])
        .await;
        let subscribers = live_subscribers(&storage, &EgressPolicy::new(false))
            .await
            .expect("list");
        assert_eq!(vec!["ops".to_owned()], names(&subscribers));
    }

    // The write boundary refuses a URL carrying a username or password; a row
    // stored with one still builds into the live list, so boot and every rebuild
    // keep delivering to it.
    #[tokio::test]
    async fn a_stored_row_with_userinfo_stays_on_the_live_list() {
        let (storage, _dir) =
            storage_with(&[("ops", "https://user:pass@hooks.example.com/cider", true)]).await;
        let subscribers = live_subscribers(&storage, &EgressPolicy::new(false))
            .await
            .expect("list");
        assert_eq!(vec!["ops".to_owned()], names(&subscribers));
    }

    #[tokio::test]
    async fn the_private_opt_in_decides_a_lan_row_at_every_rebuild() {
        let (storage, _dir) =
            storage_with(&[("ops", PUBLIC_URL, true), ("lan", PRIVATE_URL, true)]).await;
        let egress = EgressPolicy::new(true);
        assert_eq!(
            vec!["ops".to_owned(), "lan".to_owned()],
            names(&live_subscribers(&storage, &egress).await.expect("list")),
            "a LAN row is deliverable while the operator is opted in",
        );

        egress.set_allow_private(false);
        assert_eq!(
            vec!["ops".to_owned()],
            names(&live_subscribers(&storage, &egress).await.expect("list")),
            "flipping the opt-in off drops the LAN row from the next rebuild",
        );

        egress.set_allow_private(true);
        assert_eq!(
            vec!["ops".to_owned(), "lan".to_owned()],
            names(&live_subscribers(&storage, &egress).await.expect("list")),
            "flipping it back on re-admits the LAN row",
        );
    }
}

#[cfg(test)]
mod refresh_test {
    #![allow(clippy::expect_used)]
    use cider_common::settings_validation::EgressPolicy;
    use cider_events::{BusConfig, EventBus};
    use cider_storage::test_util::{TestStorage, storage};
    use cider_storage::{NewSubscriber, Storage};
    use jiff::Timestamp;
    use tempfile::TempDir;

    use super::{live_subscribers, refresh_subscribers, refresh_subscribers_fail_closed};

    const PUBLIC_URL: &str = "https://hooks.example.com/cider";
    const PRIVATE_URL: &str = "http://192.168.1.50/hook";

    async fn storage_with(rows: &[(&str, &str)]) -> (Storage, TempDir) {
        let TestStorage { storage, dir } = storage().await;
        for (name, url) in rows {
            storage
                .subscribers()
                .create(&NewSubscriber {
                    name: (*name).to_owned(),
                    url: (*url).to_owned(),
                    event_filter: "cider.media.*".to_owned(),
                    bearer: None,
                    enabled: true,
                    created_at: Timestamp::now(),
                })
                .await
                .expect("create subscriber");
        }
        (storage, dir)
    }

    async fn bus_over(storage: &Storage, egress: &EgressPolicy) -> EventBus {
        let subscribers = live_subscribers(storage, egress).await.expect("list");
        let (bus, _dispatcher) =
            EventBus::start(BusConfig::default(), subscribers).expect("event bus");
        bus
    }

    #[tokio::test]
    async fn withdrawing_the_opt_in_drops_private_targets_even_when_storage_is_unreadable() {
        let (storage, _dir) = storage_with(&[("ops", PUBLIC_URL), ("lan", PRIVATE_URL)]).await;
        let egress = EgressPolicy::new(true);
        let bus = bus_over(&storage, &egress).await;
        assert!(
            bus.subscriber_health("lan").is_some(),
            "the LAN subscriber starts on the live list",
        );

        // A closed pool fails every later read, which is the only way the rebuild
        // can fail once the row it reacts to has committed.
        storage.close().await;
        egress.set_allow_private(false);
        refresh_subscribers_fail_closed(&storage, &egress, &bus).await;

        assert!(
            bus.subscriber_health("lan").is_none(),
            "a withdrawn opt-in must stop delivery to the private target even when the rebuild              cannot read storage",
        );
        assert!(
            bus.subscriber_health("ops").is_some(),
            "the public target the new policy still permits must keep delivering",
        );
    }

    #[tokio::test]
    async fn a_permissive_refresh_leaves_the_live_list_alone_when_storage_is_unreadable() {
        let (storage, _dir) = storage_with(&[("ops", PUBLIC_URL), ("lan", PRIVATE_URL)]).await;
        let egress = EgressPolicy::new(true);
        let bus = bus_over(&storage, &egress).await;

        storage.close().await;
        refresh_subscribers(&storage, &egress, &bus).await;

        assert!(
            bus.subscriber_health("lan").is_some() && bus.subscriber_health("ops").is_some(),
            "a rebuild failure that authorizes no new egress heals on the next write instead of              pruning the live list",
        );
    }

    #[tokio::test]
    async fn a_refresh_cannot_swap_while_another_holds_the_refresh_lock() {
        let (storage, _dir) = storage_with(&[("ops", PUBLIC_URL)]).await;
        let egress = EgressPolicy::new(false);
        let (bus, _dispatcher) =
            EventBus::start(BusConfig::default(), Vec::new()).expect("event bus");

        let held = bus.refresh_guard().await;
        let refreshing = tokio::spawn({
            let (storage, egress, bus) = (storage.clone(), egress.clone(), bus.clone());
            async move { refresh_subscribers(&storage, &egress, &bus).await }
        });
        // The read-then-swap must sit wholly inside the guard: without the lock
        // the spawned refresh reads and swaps straight through this window.
        for _ in 0..64_u8 {
            tokio::task::yield_now().await;
        }
        assert!(
            bus.subscriber_health("ops").is_none(),
            "a refresh must not swap the live list while another holds the refresh lock",
        );

        drop(held);
        refreshing.await.expect("the refresh task completes");
        assert!(
            bus.subscriber_health("ops").is_some(),
            "the refresh swaps once the lock is free",
        );
    }
}
