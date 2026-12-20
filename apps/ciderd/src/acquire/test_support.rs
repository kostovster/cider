#![allow(clippy::expect_used)]

use cider_common::settings_validation::EgressPolicy;
use cider_events::{BusConfig, EventBus};
use cider_search::AdapterCache;
use jiff::SignedDuration;

// The tests' fixtures are wiremock servers on `127.0.0.1`, which the
// fail-closed default egress policy refuses, so their cache carries the
// operator's opt-in explicitly.
pub fn dialling_cache() -> AdapterCache {
    AdapterCache::with_policy(EgressPolicy::new(true))
}

pub const fn no_throttle() -> SignedDuration {
    SignedDuration::ZERO
}

// No subscriber: the bus only satisfies the collaborator constructors.
pub fn quiet_bus() -> (EventBus, tokio::task::JoinHandle<()>) {
    EventBus::start(BusConfig::default(), Vec::new()).expect("event bus")
}
