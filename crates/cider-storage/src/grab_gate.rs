use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};

#[derive(Debug, Default)]
pub struct GrabClaims {
    held: Mutex<HashSet<(&'static str, i64)>>,
}

impl GrabClaims {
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
    }
}

#[derive(Debug, Default)]
pub struct GrabGate {
    in_flight: AtomicUsize,
    // Only ever compared for equality, so wrapping past `u64::MAX` cannot hide a
    // registration from a snapshot.
    started: AtomicU64,
}

impl GrabGate {
    pub fn register(&self) -> GrabRegistration<'_> {
        // `in_flight` first: a snapshot that reads it as zero is then certain to
        // see `started` move before the push this registration covers.
        self.in_flight.fetch_add(1, Ordering::SeqCst);
        self.started.fetch_add(1, Ordering::SeqCst);
        GrabRegistration { gate: self }
    }

    pub fn mark(&self) -> Option<GrabMark> {
        let started = self.started.load(Ordering::SeqCst);
        (self.in_flight.load(Ordering::SeqCst) == 0).then_some(GrabMark(started))
    }

    pub fn none_since(&self, mark: GrabMark) -> bool {
        self.started.load(Ordering::SeqCst) == mark.0
    }

    pub fn settled(&self) -> Option<SettledGrabs<'_>> {
        self.mark().map(|mark| SettledGrabs { gate: self, mark })
    }
}

/// A moment at which no grab was registering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GrabMark(u64);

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
    }
}

/// Taken before an import loop reads a download client's queue, at a moment no
/// grab was registering.
#[must_use = "a queue snapshot counts only once confirmed"]
pub struct SettledGrabs<'gate> {
    gate: &'gate GrabGate,
    mark: GrabMark,
}

impl SettledGrabs<'_> {
    /// `snapshot`, if no grab started registering since this was taken: every
    /// registered grab behind a download in it then has its `grab_history` row.
    /// `None` otherwise, and the snapshot must be discarded.
    #[must_use]
    pub fn confirm<T>(self, snapshot: T) -> Option<T> {
        self.gate.none_since(self.mark).then_some(snapshot)
    }
}
