use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};

use tokio::sync::Notify;

#[derive(Debug, Default)]
pub struct GrabClaims {
    held: Mutex<HashSet<(&'static str, i64)>>,
    freed: Notify,
}

impl GrabClaims {
    pub async fn claim_when_free(&self, kind: &'static str, items: &[i64]) -> GrabClaim<'_> {
        loop {
            // Listening from before the look, so a claim that ends in between is
            // not missed.
            let mut freed = std::pin::pin!(self.freed.notified());
            freed.as_mut().enable();
            if let Some(claim) = self.claim(kind, items) {
                return claim;
            }
            freed.await;
        }
    }

    pub fn claim(&self, kind: &'static str, items: &[i64]) -> Option<GrabClaim<'_>> {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        if items.iter().any(|&item| held.contains(&(kind, item))) {
            return None;
        }
        held.extend(items.iter().map(|&item| (kind, item)));
        drop(held);
        Some(GrabClaim {
            claims: self,
            kind,
            items: items.to_vec(),
        })
    }
}

/// An automatic grab's hold on the library items it grabs for, while this guard
/// lives.
#[must_use = "the claim ends when this guard drops"]
pub struct GrabClaim<'claims> {
    claims: &'claims GrabClaims,
    kind: &'static str,
    items: Vec<i64>,
}

impl Drop for GrabClaim<'_> {
    fn drop(&mut self) {
        let mut held = self
            .claims
            .held
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for &item in &self.items {
            held.remove(&(self.kind, item));
        }
        drop(held);
        self.claims.freed.notify_waiters();
    }
}

#[derive(Debug, Default)]
pub struct GrabGate {
    in_flight: AtomicUsize,
    // Only ever compared for equality, so wrapping past `u64::MAX` cannot hide a
    // registration from a snapshot.
    started: AtomicU64,
    none_left: Notify,
}

impl GrabGate {
    pub async fn until_settled(&self) {
        loop {
            // Listening from before the look, as a claim's wait does.
            let mut none_left = std::pin::pin!(self.none_left.notified());
            none_left.as_mut().enable();
            if self.settled().is_some() {
                return;
            }
            none_left.await;
        }
    }

    pub fn register(&self) -> GrabRegistration<'_> {
        // `in_flight` first: a snapshot that reads it as zero is then certain to
        // see `started` move before the push this registration covers.
        self.in_flight.fetch_add(1, Ordering::SeqCst);
        self.started.fetch_add(1, Ordering::SeqCst);
        GrabRegistration { gate: self }
    }

    pub fn settled(&self) -> Option<SettledGrabs<'_>> {
        let started = self.started.load(Ordering::SeqCst);
        (self.in_flight.load(Ordering::SeqCst) == 0).then_some(SettledGrabs {
            gate: self,
            started,
        })
    }
}

/// A grab's registration, held from its download-client push until its
/// `grab_history` row (and any coverage rows) is written. Taking one never waits.
#[must_use = "the registration ends when this guard drops"]
pub struct GrabRegistration<'gate> {
    gate: &'gate GrabGate,
}

impl Drop for GrabRegistration<'_> {
    fn drop(&mut self) {
        let before = self.gate.in_flight.fetch_sub(1, Ordering::SeqCst);
        debug_assert!(
            0 < before,
            "invariant: every registration counted itself in"
        );
        if before == 1 {
            self.gate.none_left.notify_waiters();
        }
    }
}

/// Taken before an import loop reads a download client's queue, at a moment no
/// grab was registering.
#[must_use = "a queue snapshot counts only once confirmed"]
pub struct SettledGrabs<'gate> {
    gate: &'gate GrabGate,
    started: u64,
}

impl SettledGrabs<'_> {
    /// `snapshot`, if no grab started registering since this was taken: every
    /// registered grab behind a download in it then has its `grab_history` row.
    /// `None` otherwise, and the snapshot must be discarded.
    #[must_use]
    pub fn confirm<T>(self, snapshot: T) -> Option<T> {
        (self.gate.started.load(Ordering::SeqCst) == self.started).then_some(snapshot)
    }
}
