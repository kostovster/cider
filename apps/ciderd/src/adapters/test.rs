use cider_common::settings_validation::EgressPolicy;
use cider_storage::NewSubscriber;
use cider_storage::test_util::{TestStorage, storage};
use jiff::Timestamp;

use super::build_event_bus;

fn new_subscriber(name: &str, url: &str, enabled: bool) -> NewSubscriber {
    NewSubscriber {
        name: name.to_owned(),
        url: url.to_owned(),
        event_filter: "cider.media.*".to_owned(),
        bearer: None,
        enabled,
        created_at: Timestamp::now(),
    }
}

#[tokio::test]
async fn build_event_bus_keeps_only_enabled_valid_subscribers() {
    let TestStorage { storage, dir: _dir } = storage().await;
    // One enabled valid public subscriber, one enabled-but-loopback (invalid,
    // skipped), one valid-but-disabled (filtered before validation).
    storage
        .subscribers()
        .create(&new_subscriber("good", "https://hooks.example.com/a", true))
        .await
        .expect("create good");
    storage
        .subscribers()
        .create(&new_subscriber("loopback", "http://127.0.0.1:8/b", true))
        .await
        .expect("create loopback");
    storage
        .subscribers()
        .create(&new_subscriber("off", "https://hooks.example.com/c", false))
        .await
        .expect("create disabled");

    let (bus, dispatcher) = build_event_bus(&storage, 1, &EgressPolicy::new(false))
        .await
        .expect("build event bus");

    // The bus keys health by subscriber name: only `good` was registered.
    assert!(
        bus.subscriber_health("good").is_some(),
        "the enabled valid subscriber is registered",
    );
    assert!(
        bus.subscriber_health("loopback").is_none(),
        "the loopback subscriber was skipped by the SSRF re-validation",
    );
    assert!(
        bus.subscriber_health("off").is_none(),
        "the disabled subscriber was filtered before the bus was built",
    );

    drop(bus);
    dispatcher.await.expect("dispatcher winds down");
    storage.close().await;
}

#[tokio::test]
async fn build_event_bus_allow_private_registers_a_lan_subscriber() {
    let TestStorage { storage, dir: _dir } = storage().await;
    storage
        .subscribers()
        .create(&new_subscriber("lan", "http://10.0.0.5/hook", true))
        .await
        .expect("create lan");

    // Default-deny: the private target is skipped, so the bus has no
    // subscriber to key health by.
    let (deny_bus, deny_dispatcher) = build_event_bus(&storage, 1, &EgressPolicy::new(false))
        .await
        .expect("build deny bus");
    assert!(
        deny_bus.subscriber_health("lan").is_none(),
        "private target skipped under default-deny",
    );
    drop(deny_bus);
    deny_dispatcher.await.expect("deny dispatcher winds down");

    // allow_private: the same row is now registered.
    let (allow_bus, allow_dispatcher) = build_event_bus(&storage, 1, &EgressPolicy::new(true))
        .await
        .expect("build allow bus");
    assert!(
        allow_bus.subscriber_health("lan").is_some(),
        "private target registered when allow_private is true",
    );
    drop(allow_bus);
    allow_dispatcher.await.expect("allow dispatcher winds down");
    storage.close().await;
}

#[test]
fn build_musicbrainz_without_user_agent_is_none() {
    let block = crate::config::MusicBrainzBlock::default();
    // `MusicBrainzProvider` is not `Debug`, so match rather than `.expect`.
    match super::build_musicbrainz(&block) {
        Ok(None) => {}
        Ok(Some(_)) => panic!("no user_agent must fail closed (Ok(None))"),
        Err(err) => panic!("absent UA must not error: {err}"),
    }
}

#[tokio::test]
async fn build_musicbrainz_with_user_agent_builds() {
    // Async: `MusicBrainzProvider::create` spawns the rate-limiter refill
    // task, which needs a tokio runtime.
    let block = crate::config::MusicBrainzBlock {
        user_agent: Some("cider/0.1.0 (you@example.com)".to_owned()),
        base_url: None,
    };
    match super::build_musicbrainz(&block) {
        Ok(Some(_)) => {}
        Ok(None) => panic!("a configured user_agent must build a provider"),
        Err(err) => panic!("configured UA must build: {err}"),
    }
}

#[test]
fn build_musicbrainz_rejects_non_https_non_loopback_base_url() {
    let block = crate::config::MusicBrainzBlock {
        user_agent: Some("cider/0.1.0 (you@example.com)".to_owned()),
        base_url: Some("http://evil.example.com/ws/2/".to_owned()),
    };
    match super::build_musicbrainz(&block) {
        Err(err) => assert!(err.contains("must be https"), "got {err}"),
        Ok(_) => panic!("http non-loopback base must be rejected"),
    }
}

#[test]
fn require_secure_base_url_accepts_https_and_loopback_http() {
    let https = url::Url::parse("https://musicbrainz.org/ws/2/").expect("url");
    assert!(super::require_secure_base_url(&https).is_ok());
    let loopback = url::Url::parse("http://127.0.0.1:1234/ws/2/").expect("url");
    assert!(super::require_secure_base_url(&loopback).is_ok());
    let localhost = url::Url::parse("http://localhost:1234/ws/2/").expect("url");
    assert!(super::require_secure_base_url(&localhost).is_ok());
    let cleartext = url::Url::parse("http://mirror.example.com/ws/2/").expect("url");
    assert!(super::require_secure_base_url(&cleartext).is_err());
}
