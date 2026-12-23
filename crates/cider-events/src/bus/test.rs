#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::time::{Duration, Instant as RealInstant};

use tokio::time::{Instant, timeout};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{BusConfig, DEFAULT_QUEUE_CAPACITY, DEFAULT_WORKERS, EventBus, PublishError};
use crate::delivery::RETRY_SCHEDULE;
use crate::event::{Event, FilePayload, IndexerFailed, MediaImported};
use crate::health::{DeliveryOutcome, HealthSnapshot};
use crate::subscriber::Subscriber;
use crate::url::SafeWebhookUrl;
use cider_core::{QualityTier, TmdbId};
use url::Url;

const HOOK_PATH: &str = "/cider-events";
// Real time a test waits for a delivery before calling it held back.
const HANG_GUARD: Duration = Duration::from_secs(10);

// Build a `SafeWebhookUrl` for a loopback wiremock target via the test-only trusted constructor (`parse` correctly rejects loopback).
fn test_url(raw: &str) -> SafeWebhookUrl {
    SafeWebhookUrl::from_url_trusted(Url::parse(raw).expect("valid test url"))
}

// A capture server on its own listener. `MockServer::start` draws from a
// process-global pool that recycles a listener to the next test the moment
// this one drops it, so a delivery still in flight at teardown is recorded
// against whichever capture now holds that port — breaking its exact
// `expect(n)`.
async fn capture_server() -> MockServer {
    MockServer::builder().start().await
}

fn client() -> reqwest::Client {
    cider_http::client::Builder::new()
        .build()
        .expect("client build")
}

fn fast_config(queue_capacity: usize, workers: usize) -> BusConfig {
    BusConfig {
        queue_capacity,
        workers,
        retry_schedule: vec![Duration::from_millis(1), Duration::from_millis(1)],
        ..BusConfig::default()
    }
}

fn imported() -> Event {
    Event::MediaImported(MediaImported {
        movie_id: 42,
        tmdb_id: TmdbId::try_from(550_i64).expect("tmdb"),
        title: "Fight Club".to_owned(),
        year: Some(1999),
        file: FilePayload::new("/lib/x.mkv".to_owned(), 1024, QualityTier::BluRay1080p),
    })
}

fn indexer_failed() -> Event {
    Event::IndexerFailed(IndexerFailed {
        indexer: "nzbgeek".to_owned(),
        reason: "timeout".to_owned(),
    })
}

fn subscriber(server: &MockServer, name: &str, patterns: &[&str]) -> Subscriber {
    Subscriber::new(
        name,
        test_url(&format!("{}{HOOK_PATH}", server.uri())),
        None,
        patterns.iter().map(|p| (*p).to_owned()).collect(),
    )
}

// Bounded by a real timeout so a hang fails the test rather than wedging the suite.
async fn await_outcome(bus: &EventBus, name: &str) -> DeliveryOutcome {
    timeout(Duration::from_secs(5), async {
        loop {
            let health = bus.subscriber_health(name).expect("health handle");
            if let Some(record) = health.snapshot().recent.last().copied() {
                return record.outcome;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("delivery recorded within timeout")
}

#[test]
fn default_config_matches_decision_1_4() {
    let config = BusConfig::default();
    assert_eq!(DEFAULT_QUEUE_CAPACITY, config.queue_capacity);
    assert_eq!(DEFAULT_WORKERS, config.workers);
    // Retry 5s / 30s / 5min — three retries after the initial
    // attempt. The schedule holds one wait per retry.
    assert_eq!(3, config.retry_schedule.len(), "three retries");
    assert_eq!(Duration::from_secs(5), config.retry_schedule[0]);
    assert_eq!(Duration::from_secs(30), config.retry_schedule[1]);
    assert_eq!(Duration::from_mins(5), config.retry_schedule[2]);
}

#[tokio::test]
async fn filter_excludes_non_matching_subscriber() {
    let media_server = capture_server().await;
    Mock::given(method("POST"))
        .and(path(HOOK_PATH))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&media_server)
        .await;
    // The indexer-only subscriber must receive nothing for a media event.
    let indexer_server = capture_server().await;
    Mock::given(method("POST"))
        .and(path(HOOK_PATH))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&indexer_server)
        .await;

    let media_sub = subscriber(&media_server, "media", &["cider.media.*"]);
    let indexer_sub = subscriber(&indexer_server, "indexer", &["cider.indexer.*"]);
    let (bus, _dispatcher) =
        EventBus::start_with_client(fast_config(8, 2), vec![media_sub, indexer_sub], client());
    bus.publish(imported()).expect("publish");

    assert_eq!(
        DeliveryOutcome::Delivered,
        await_outcome(&bus, "media").await
    );
    // The indexer subscriber's expect(0) is asserted on server drop; give
    // the dispatcher a beat to have made any (erroneous) call first.
    tokio::task::yield_now().await;
    assert!(
        bus.subscriber_health("indexer")
            .expect("health")
            .snapshot()
            .recent
            .is_empty(),
        "non-matching subscriber must record no delivery",
    );
}

#[tokio::test]
async fn matching_event_type_routes_to_the_right_subscriber() {
    let server = capture_server().await;
    Mock::given(method("POST"))
        .and(path(HOOK_PATH))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;

    let sub = subscriber(&server, "indexer", &["cider.indexer.*"]);
    let (bus, _dispatcher) = EventBus::start_with_client(fast_config(8, 2), vec![sub], client());
    bus.publish(indexer_failed()).expect("publish");

    assert_eq!(
        DeliveryOutcome::Delivered,
        await_outcome(&bus, "indexer").await
    );
}

#[tokio::test]
async fn full_queue_drops_and_counts_without_blocking() {
    // A slow server, so no delivery finishes while the publisher floods the
    // bounded queue.
    let server = capture_server().await;
    Mock::given(method("POST"))
        .and(path(HOOK_PATH))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(30)))
        .mount(&server)
        .await;

    let sub = subscriber(&server, "media", &["cider.media.*"]);
    // Queue depth 1: the publisher never yields to the dispatcher, so the
    // queue fills and subsequent publishes must drop.
    let (bus, _dispatcher) = EventBus::start_with_client(fast_config(1, 1), vec![sub], client());

    // Flood synchronously: publish never awaits, so a busy worker cannot
    // block the publisher — every overflow is a counted drop, not a stall.
    let mut dropped = 0_u64;
    for _ in 0..200 {
        if bus.publish(imported()) == Err(PublishError::QueueFull) {
            dropped += 1;
        }
    }
    assert!(dropped > 0, "a full queue must drop at least one event");
    assert_eq!(
        dropped,
        bus.dropped_count(),
        "drop counter must match drops"
    );
}

// The paused clock cannot auto-advance while a blocking task runs, so the
// dead subscriber's back-off never elapses; the real-time guard only ends a
// wait for a delivery that is held back.
#[tokio::test(start_paused = true)]
async fn a_dead_subscribers_retry_back_off_does_not_hold_another_subscribers_delivery() {
    let (release_clock, clock_held) = mpsc::channel::<()>();
    let frozen = tokio::task::spawn_blocking(move || clock_held.recv());
    let (dead_server, dead) = answering(503, "dead").await;
    let (live_server, live) = answering(200, "live").await;
    let config = BusConfig {
        workers: 1,
        ..BusConfig::default()
    };
    let (bus, _dispatcher) = EventBus::start_with_client(config, vec![dead, live], client());

    bus.publish(imported()).expect("publish");
    assert!(
        received_at_least(&dead_server, 1).await >= 1,
        "the dead subscriber's first attempt is made",
    );
    let live_delivered = received_at_least(&live_server, 1).await >= 1;
    drop(release_clock);
    frozen
        .await
        .expect("the clock guard task joins")
        .expect_err("the guard ends when its sender drops");

    assert!(
        live_delivered,
        "the live subscriber's delivery waited behind the dead subscriber's {:?} retry back-off",
        RETRY_SCHEDULE[0],
    );
}

// Same frozen clock: the down subscriber's deliveries stay in their retry
// wait for the whole test, so none of them ever leaves the in-flight set.
#[tokio::test(start_paused = true)]
async fn a_down_subscriber_holds_at_most_the_queue_capacity_of_deliveries() {
    const CAP: usize = 2;
    let (release_clock, clock_held) = mpsc::channel::<()>();
    let frozen = tokio::task::spawn_blocking(move || clock_held.recv());
    let (dead_server, dead) = answering(503, "dead").await;
    let config = BusConfig {
        queue_capacity: CAP,
        workers: 1,
        ..BusConfig::default()
    };
    let (bus, _dispatcher) = EventBus::start_with_client(config, vec![dead], client());

    // CAP deliveries in flight, one event held by the dispatcher waiting
    // for a slot, CAP queued: the next publish finds the queue full. Each
    // delivery in flight makes one attempt, then waits out its back-off.
    let mut published = Vec::new();
    for _ in 0..(2 * CAP + 2) {
        published.push(bus.publish(imported()));
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
    }
    received_at_least(&dead_server, CAP).await;
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    let attempted = received(&dead_server).await;
    drop(release_clock);
    frozen
        .await
        .expect("the clock guard task joins")
        .expect_err("the guard ends when its sender drops");

    let mut expected = vec![Ok(()); 2 * CAP + 1];
    expected.push(Err(PublishError::QueueFull));
    assert_eq!(
        (CAP, expected, 1),
        (attempted, published, bus.dropped_count()),
        "deliveries in flight stop at the cap, then events queue, then they drop",
    );
}

// The down subscriber's delivery holds the only in-flight slot while the
// clock is frozen, so the dispatcher waits there with the second
// subscriber's delivery still to start.
#[tokio::test(start_paused = true)]
async fn a_subscriber_removed_while_the_dispatcher_waits_at_the_cap_gets_nothing() {
    let (release_clock, clock_held) = mpsc::channel::<()>();
    let frozen = tokio::task::spawn_blocking(move || clock_held.recv());
    let (dead_server, dead) = answering(503, "dead").await;
    let (removed_server, removed) = answering(200, "removed").await;
    let config = BusConfig {
        queue_capacity: 1,
        workers: 1,
        ..BusConfig::default()
    };
    let (bus, dispatcher) =
        EventBus::start_with_client(config, vec![dead.clone(), removed], client());

    bus.publish(imported()).expect("publish");
    assert!(
        received_at_least(&dead_server, 1).await >= 1,
        "the down subscriber's first attempt is made",
    );
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    bus.replace_subscribers(&[dead]);
    drop(release_clock);
    frozen
        .await
        .expect("the clock guard task joins")
        .expect_err("the guard ends when its sender drops");
    drop(bus);
    dispatcher
        .await
        .expect("the dispatcher drains its deliveries");

    assert_eq!(
        0,
        received(&removed_server).await,
        "a subscriber removed before its delivery started hears nothing",
    );
}

#[tokio::test]
async fn dispatcher_exits_when_all_handles_dropped() {
    let server = capture_server().await;
    Mock::given(method("POST"))
        .and(path(HOOK_PATH))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let sub = subscriber(&server, "media", &["cider.media.*"]);
    let (bus, dispatcher) = EventBus::start_with_client(fast_config(8, 2), vec![sub], client());
    let start = Instant::now();
    drop(bus);
    timeout(Duration::from_secs(5), dispatcher)
        .await
        .expect("dispatcher joins after handles drop")
        .expect("dispatcher task did not panic");
    assert!(start.elapsed() < Duration::from_secs(5));
}

// A completion signal independent of the capped health ring.
async fn received(server: &MockServer) -> usize {
    server
        .received_requests()
        .await
        .map_or(0, |requests| requests.len())
}

#[tokio::test]
async fn steady_state_reaps_finished_delivery_tasks() {
    let server = capture_server().await;
    Mock::given(method("POST"))
        .and(path(HOOK_PATH))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let sub = subscriber(&server, "media", &["cider.media.*"]);
    // Queue deep enough to hold the whole burst without dropping.
    let (bus, _dispatcher) = EventBus::start_with_client(fast_config(256, 4), vec![sub], client());

    let burst = 64_usize;
    for _ in 0..burst {
        bus.publish(imported()).expect("publish");
    }
    timeout(Duration::from_secs(10), async {
        while received(&server).await < burst {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("all deliveries reach the server within the timeout");

    // The dispatcher reaps the deliveries that finished before each event it
    // takes, so further events shrink the set back to in-flight work; a set
    // reaped only at shutdown keeps one entry per event and only grows.
    let reaped = timeout(Duration::from_secs(10), async {
        loop {
            bus.publish(imported()).expect("publish");
            tokio::task::yield_now().await;
            let retained = bus.shared.retained.load(Ordering::Relaxed);
            if retained < burst {
                break retained;
            }
        }
    })
    .await;
    assert!(
        reaped.is_ok(),
        "the reaped set must fall below the burst size of {burst} once the burst is delivered",
    );
}

#[tokio::test]
async fn refresh_registers_a_new_subscriber_without_a_restart() {
    let server = capture_server().await;
    Mock::given(method("POST"))
        .and(path(HOOK_PATH))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;

    let (bus, _dispatcher) = EventBus::start_with_client(fast_config(8, 2), Vec::new(), client());
    assert!(
        bus.subscriber_health("media").is_none(),
        "the bus must start with nothing registered",
    );

    bus.replace_subscribers(&[subscriber(&server, "media", &["cider.media.*"])]);
    bus.publish(imported()).expect("publish");

    assert_eq!(
        DeliveryOutcome::Delivered,
        await_outcome(&bus, "media").await,
        "a subscriber added after start must receive without restarting the bus",
    );
}

#[tokio::test]
async fn refresh_retargets_an_edited_subscriber_url() {
    let before = capture_server().await;
    Mock::given(method("POST"))
        .and(path(HOOK_PATH))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&before)
        .await;
    let after = capture_server().await;
    Mock::given(method("POST"))
        .and(path(HOOK_PATH))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&after)
        .await;

    let (bus, _dispatcher) = EventBus::start_with_client(
        fast_config(8, 2),
        vec![subscriber(&before, "media", &["cider.media.*"])],
        client(),
    );
    bus.replace_subscribers(&[subscriber(&after, "media", &["cider.media.*"])]);
    bus.publish(imported()).expect("publish");

    assert_eq!(
        DeliveryOutcome::Delivered,
        await_outcome(&bus, "media").await
    );
    assert_eq!(
        1,
        received(&after).await,
        "the edited URL must receive the event",
    );
    assert_eq!(
        0,
        received(&before).await,
        "the pre-edit URL must receive nothing once the swap landed",
    );
}

#[tokio::test]
async fn refresh_drops_a_removed_subscriber_from_delivery() {
    let removed = capture_server().await;
    Mock::given(method("POST"))
        .and(path(HOOK_PATH))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&removed)
        .await;
    // A subscriber that survives the swap is the barrier: once it records an
    // outcome the dispatcher has finished fanning this event out, so the
    // removed target's zero-delivery assertion is not merely early.
    let kept = capture_server().await;
    Mock::given(method("POST"))
        .and(path(HOOK_PATH))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&kept)
        .await;

    let (bus, _dispatcher) = EventBus::start_with_client(
        fast_config(8, 2),
        vec![
            subscriber(&removed, "media", &["cider.media.*"]),
            subscriber(&kept, "ops", &["cider.media.*"]),
        ],
        client(),
    );
    bus.replace_subscribers(&[subscriber(&kept, "ops", &["cider.media.*"])]);
    bus.publish(imported()).expect("publish");

    assert_eq!(DeliveryOutcome::Delivered, await_outcome(&bus, "ops").await);
    assert_eq!(
        0,
        received(&removed).await,
        "a subscriber left out of the refresh must receive nothing",
    );
    assert!(
        bus.subscriber_health("media").is_none(),
        "a removed subscriber must no longer be registered",
    );
}

#[tokio::test]
async fn refresh_carries_health_across_a_surviving_subscriber() {
    let server = capture_server().await;
    Mock::given(method("POST"))
        .and(path(HOOK_PATH))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let (bus, _dispatcher) = EventBus::start_with_client(
        fast_config(8, 2),
        vec![subscriber(&server, "media", &["cider.media.*"])],
        client(),
    );
    bus.publish(imported()).expect("publish");
    assert_eq!(
        DeliveryOutcome::Delivered,
        await_outcome(&bus, "media").await
    );
    let before = bus.subscriber_health("media").expect("health").snapshot();

    bus.replace_subscribers(&[subscriber(&server, "media", &["cider.indexer.*"])]);

    assert_eq!(
        before,
        bus.subscriber_health("media").expect("health").snapshot(),
        "a name that survives the refresh keeps its recorded outcomes",
    );
}

#[tokio::test]
async fn refresh_drops_health_when_a_subscriber_leaves_the_list() {
    let server = capture_server().await;
    Mock::given(method("POST"))
        .and(path(HOOK_PATH))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let (bus, _dispatcher) = EventBus::start_with_client(
        fast_config(8, 2),
        vec![subscriber(&server, "media", &["cider.media.*"])],
        client(),
    );
    bus.publish(imported()).expect("publish");
    assert_eq!(
        DeliveryOutcome::Delivered,
        await_outcome(&bus, "media").await
    );

    bus.replace_subscribers(&[]);
    bus.replace_subscribers(&[subscriber(&server, "media", &["cider.media.*"])]);

    assert_eq!(
        HealthSnapshot::default(),
        bus.subscriber_health("media").expect("health").snapshot(),
        "a name that left the list starts a fresh record when it comes back",
    );
}

#[tokio::test]
async fn panicked_delivery_task_is_observed_not_lost() {
    // A panicking delivery task must reach the reaping path as a
    // JoinError (which the dispatcher logs) instead of vanishing.
    let mut tasks: tokio::task::JoinSet<()> = tokio::task::JoinSet::new();
    tasks.spawn(async { panic!("delivery boom") });
    let joined = tasks.join_next().await.expect("one spawned task");
    let err = joined.expect_err("a panicked task must surface as a JoinError");
    assert!(err.is_panic(), "the join error must report a panic");
    // The dispatcher helper consumes it without re-propagating the panic.
    super::observe_delivery(Err(err));
}

async fn answering(status: u16, name: &str) -> (MockServer, Subscriber) {
    let server = capture_server().await;
    Mock::given(method("POST"))
        .and(path(HOOK_PATH))
        .respond_with(ResponseTemplate::new(status))
        .mount(&server)
        .await;
    let subscriber = subscriber(&server, name, &["cider.media.*"]);
    (server, subscriber)
}

// Waits on the real clock, since these tests hold the tokio clock still.
async fn received_at_least(server: &MockServer, count: usize) -> usize {
    let deadline = RealInstant::now() + HANG_GUARD;
    let mut received_now = received(server).await;
    while received_now < count && RealInstant::now() < deadline {
        tokio::task::yield_now().await;
        received_now = received(server).await;
    }
    received_now
}
