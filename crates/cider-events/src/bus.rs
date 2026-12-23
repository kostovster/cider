//! The in-memory [`EventBus`] and its dispatcher.
//!
//! [`EventBus::publish`] queues an event without blocking (a full queue drops it
//! and counts the drop), and the dispatcher delivers it to every subscriber whose
//! globs match, recording each outcome on that subscriber's [`SubscriberHealth`].
//! Dropping every handle closes the queue; the dispatcher then drains in-flight
//! deliveries and exits.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use arc_swap::ArcSwap;
use cider_common::settings_validation::EgressPolicy;
use jiff::Timestamp;
use reqwest::Client;
use tokio::sync::{Semaphore, mpsc};
use tokio::task::JoinHandle;

use crate::delivery::{RETRY_SCHEDULE, deliver, delivery_client};
use crate::event::Event;
use crate::health::SubscriberHealth;
use crate::subscriber::Subscriber;

/// Default bounded-queue depth — events buffered before the publisher's
/// `try_send` starts dropping.
pub const DEFAULT_QUEUE_CAPACITY: usize = 1024;
/// Default concurrent delivery-attempt count (`webhooks_settings.workers`).
pub const DEFAULT_WORKERS: usize = 4;
// The fewest permits or slots a pool gets, whatever its configured size.
const MIN_POOL_SLOTS: usize = 1;

/// Bus tuning: queue depth, worker (concurrency) count, and per-attempt retry
/// schedule.
#[derive(Debug, Clone)]
pub struct BusConfig {
    /// Queue depth before publish drops, and the cap on deliveries in flight.
    pub queue_capacity: usize,
    /// Maximum concurrent delivery attempts.
    pub workers: usize,
    /// Inter-attempt waits passed to [`deliver`].
    pub retry_schedule: Vec<Duration>,
    /// The operator's egress opt-in the delivery client judges every resolved
    /// subscriber address by ([`delivery_client`]); a live handle, so a flip
    /// reaches the running bus at its next new connection — a keep-alive
    /// connection already open is reused until it idles out of the pool. The
    /// default refuses private targets.
    pub egress: EgressPolicy,
}

impl Default for BusConfig {
    fn default() -> Self {
        Self {
            queue_capacity: DEFAULT_QUEUE_CAPACITY,
            workers: DEFAULT_WORKERS,
            retry_schedule: RETRY_SCHEDULE.to_vec(),
            egress: EgressPolicy::default(),
        }
    }
}

#[derive(Clone)]
struct Registration {
    subscriber: Subscriber,
    health: SubscriberHealth,
}

struct Shared {
    registrations: ArcSwap<Vec<Registration>>,
    // Serializes a caller's read-then-swap against another's. The dispatcher never takes it.
    refresh_lock: tokio::sync::Mutex<()>,
    client: Client,
    attempts: Semaphore,
    in_flight: Arc<Semaphore>,
    retry_schedule: Vec<Duration>,
    dropped: AtomicU64,
    // Test-only gauge of delivery tasks currently held in the dispatcher `JoinSet` (spawned minus reaped).
    #[cfg(test)]
    retained: std::sync::atomic::AtomicUsize,
}

/// A cloneable handle to a running event bus.
///
/// Clones share the same queue, drop counter, and subscriber health handles.
/// Dropping every clone closes the queue and lets the dispatcher wind down.
#[derive(Clone)]
pub struct EventBus {
    queue: mpsc::Sender<Event>,
    shared: Arc<Shared>,
}

/// Why a [`EventBus::publish`] call could not enqueue an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublishError {
    /// The bounded queue was full; the event was dropped and the drop counter
    /// incremented. Publishing never blocks, so this is the only backpressure
    /// signal a caller sees.
    QueueFull,
    /// The dispatcher has shut down (every handle but this one was dropped and
    /// the receiver closed). No further events will be delivered.
    BusClosed,
}

impl EventBus {
    /// Start a bus over `subscribers` with `config`, returning the handle and
    /// the dispatcher task's join handle.
    ///
    /// Builds the shared [`delivery_client`] under `config.egress`: it follows
    /// no redirect — webhook delivery POSTs to an operator-supplied destination
    /// and a followed redirect would turn it into an SSRF amplifier — and it
    /// refuses a subscriber hostname resolving to a forbidden address. The
    /// dispatcher runs until every [`EventBus`] clone is dropped.
    ///
    /// # Errors
    /// Returns [`reqwest::Error`] if the default HTTP client fails to build.
    pub fn start(
        config: BusConfig,
        subscribers: Vec<Subscriber>,
    ) -> Result<(Self, JoinHandle<()>), reqwest::Error> {
        let client = delivery_client(config.egress.clone())?;
        Ok(Self::start_with_client(config, subscribers, client))
    }

    /// Start a bus with a caller-supplied HTTP client (the test seam).
    #[must_use]
    pub fn start_with_client(
        config: BusConfig,
        subscribers: Vec<Subscriber>,
        client: Client,
    ) -> (Self, JoinHandle<()>) {
        let registrations: Vec<Registration> = subscribers
            .into_iter()
            .map(|subscriber| Registration {
                subscriber,
                health: SubscriberHealth::new(),
            })
            .collect();
        let attempts = Semaphore::new(config.workers.max(MIN_POOL_SLOTS));
        // A delivery holds a slot from spawn to its last retry, so a down
        // subscriber keeps at most a queue's worth of events alive.
        let in_flight = Arc::new(Semaphore::new(config.queue_capacity.max(MIN_POOL_SLOTS)));
        let shared = Arc::new(Shared {
            registrations: ArcSwap::from_pointee(registrations),
            refresh_lock: tokio::sync::Mutex::new(()),
            client,
            attempts,
            in_flight,
            retry_schedule: config.retry_schedule,
            dropped: AtomicU64::new(0),
            #[cfg(test)]
            retained: std::sync::atomic::AtomicUsize::new(0),
        });
        let (queue, receiver) = mpsc::channel(config.queue_capacity.max(MIN_POOL_SLOTS));
        let dispatcher = tokio::spawn(dispatch_loop(Arc::clone(&shared), receiver));
        (Self { queue, shared }, dispatcher)
    }

    /// Publish an event onto the bus without blocking.
    ///
    /// Envelopes the event once, then `try_send`s it. A full queue drops the
    /// event and bumps the drop counter ([`PublishError::QueueFull`]); a
    /// shut-down dispatcher yields [`PublishError::BusClosed`]. Neither path
    /// blocks the caller.
    ///
    /// # Errors
    /// Returns [`PublishError`] when the event could not be enqueued.
    pub fn publish(&self, event: Event) -> Result<(), PublishError> {
        match self.queue.try_send(event) {
            Ok(()) => Ok(()),
            Err(mpsc::error::TrySendError::Full(_)) => {
                self.shared.dropped.fetch_add(1, Ordering::Relaxed);
                tracing::warn!(
                    dropped_total = self.dropped_count(),
                    "event bus queue full; dropping event (backpressure)",
                );
                Err(PublishError::QueueFull)
            }
            Err(mpsc::error::TrySendError::Closed(_)) => Err(PublishError::BusClosed),
        }
    }

    /// Total events dropped due to queue backpressure since start.
    #[must_use]
    pub fn dropped_count(&self) -> u64 {
        self.shared.dropped.load(Ordering::Relaxed)
    }

    /// The health handle for the subscriber named `name`, if registered.
    #[must_use]
    pub fn subscriber_health(&self, name: &str) -> Option<SubscriberHealth> {
        self.shared
            .registrations
            .load()
            .iter()
            .find(|r| r.subscriber.name == name)
            .map(|r| r.health.clone())
    }

    /// Replace the bus's subscriber list on the running dispatcher.
    ///
    /// The new set is in force for every delivery that starts after this
    /// returns, a queued event's included — no restart. A
    /// subscriber whose name survives the swap keeps its [`SubscriberHealth`]
    /// handle and therefore its recorded outcomes; a name that leaves the list
    /// takes its health state with it, and a later re-registration under that
    /// name starts a fresh record.
    ///
    /// Health continuity is keyed by name, so two subscribers sharing one name
    /// share one health handle from the first swap onward. Callers that mint
    /// subscribers from operator-supplied rows are expected to reject duplicate
    /// names at their write boundary.
    pub fn replace_subscribers(&self, subscribers: &[Subscriber]) {
        self.shared
            .registrations
            .rcu(|current| register(current, subscribers));
    }

    /// Drop every registered subscriber `keep` rejects, leaving the rest — and
    /// their health handles — untouched.
    ///
    /// The narrowing complement of [`Self::replace_subscribers`], for a caller
    /// that must shrink the live list but cannot rebuild it: it works from the
    /// registrations the bus already holds, so it needs no external state and
    /// cannot fail. As with a replace, deliveries already spawned run to
    /// completion.
    pub fn retain_subscribers(&self, keep: &dyn Fn(&Subscriber) -> bool) {
        self.shared.registrations.rcu(|current| {
            current
                .iter()
                .filter(|registration| keep(&registration.subscriber))
                .cloned()
                .collect::<Vec<_>>()
        });
    }

    /// Take the bus's refresh lock, serializing this caller's read-then-swap
    /// against every other holder's.
    ///
    /// [`Self::replace_subscribers`] is atomic on its own, but a caller that
    /// computes the list from an external source reads that source *before*
    /// swapping; two such callers otherwise interleave (A reads, B reads, B
    /// swaps, A swaps) and the older snapshot wins. Holding this guard across
    /// both the read and the swap makes the pair one critical section. It is a
    /// [`tokio::sync::Mutex`] precisely because the read is an `.await`, and the
    /// dispatcher never takes it — it only ever loads the cell — so a slow
    /// refresh can never stall delivery.
    pub async fn refresh_guard(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.shared.refresh_lock.lock().await
    }
}

async fn dispatch_loop(shared: Arc<Shared>, mut receiver: mpsc::Receiver<Event>) {
    let mut tasks: tokio::task::JoinSet<()> = tokio::task::JoinSet::new();
    while let Some(event) = receiver.recv().await {
        // Reap deliveries that finished since the previous event. A `JoinSet`
        // holds each finished task entry until it is joined, so without this
        // steady-state drain the set would grow for the dispatcher whole
        // uptime (a slow leak) and a panicked delivery would go unseen until
        // shutdown. The semaphore bounds concurrency, not the set size.
        while let Some(joined) = tasks.try_join_next() {
            #[cfg(test)]
            shared.retained.fetch_sub(1, Ordering::Relaxed);
            observe_delivery(joined);
        }
        let envelope = match event.as_cloudevents() {
            Ok(envelope) => Arc::new(envelope),
            Err(err) => {
                tracing::error!(
                    event_type = event.event_type(),
                    error = %err,
                    "failed to build CloudEvents envelope; dropping event",
                );
                continue;
            }
        };
        // The subscribers matching when the event is taken, each named with its
        // place among same-named registrations (a legacy duplicate name).
        let wanted: Vec<(String, usize)> = {
            let registrations = shared.registrations.load();
            registrations
                .iter()
                .enumerate()
                .filter(|(_, registration)| registration.subscriber.wants(&envelope.event_type))
                .map(|(index, registration)| {
                    let name = &registration.subscriber.name;
                    let earlier = registrations[..index]
                        .iter()
                        .filter(|other| other.subscriber.name == *name)
                        .count();
                    (name.clone(), earlier)
                })
                .collect()
        };
        for (name, earlier) in wanted {
            // Waiting here stops the dispatcher receiving, so events queue and
            // a full queue drops and counts.
            let Ok(slot) = Arc::clone(&shared.in_flight).acquire_owned().await else {
                unreachable!("invariant: the in-flight pool is never closed");
            };
            // Read again after the wait: a subscriber removed or edited while it
            // lasted is delivered as it stands now, or not at all.
            let Some(registration) = shared
                .registrations
                .load()
                .iter()
                .filter(|registration| registration.subscriber.name == name)
                .nth(earlier)
                .filter(|registration| registration.subscriber.wants(&envelope.event_type))
                .cloned()
            else {
                continue;
            };
            #[cfg(test)]
            shared.retained.fetch_add(1, Ordering::Relaxed);
            let shared = Arc::clone(&shared);
            let envelope = Arc::clone(&envelope);
            let Registration { subscriber, health } = registration;
            tasks.spawn(async move {
                let _slot = slot;
                let outcome = deliver(
                    &shared.client,
                    &subscriber,
                    &envelope,
                    &shared.retry_schedule,
                    &shared.attempts,
                )
                .await;
                health.record(outcome, Timestamp::now());
            });
        }
    }
    // Final drain at shutdown: await every straggler and surface a panic.
    while let Some(joined) = tasks.join_next().await {
        observe_delivery(joined);
    }
}

// Carrying over the handle held by a `previous` registration of the same name so a surviving subscriber's recorded outcomes live across a swap.
fn register(previous: &[Registration], subscribers: &[Subscriber]) -> Vec<Registration> {
    subscribers
        .iter()
        .map(|subscriber| Registration {
            subscriber: subscriber.clone(),
            health: previous
                .iter()
                .find(|carried| carried.subscriber.name == subscriber.name)
                .map_or_else(SubscriberHealth::new, |carried| carried.health.clone()),
        })
        .collect()
}

// A panicked delivery task is surfaced as an error rather than being lost.
fn observe_delivery(joined: Result<(), tokio::task::JoinError>) {
    if let Err(err) = joined {
        tracing::error!(error = %err, "webhook delivery task panicked");
    }
}

#[cfg(test)]
mod test;
