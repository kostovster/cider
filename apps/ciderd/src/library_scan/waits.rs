//! What a running library scan waits for: a metadata provider that does not
//! answer, and a setting that is missing.

use std::sync::{Mutex, MutexGuard, PoisonError};

use cider_api::{EventHub, ScanDeferral};

use super::position::ScanPosition;
use super::{ScanError, Unanswered};

// Consecutive deferrals of one unit before the run fails. Each retry re-runs the unit's
// provider calls, so a timing-out provider stretches the ceiling to minutes; a wedged
// provider still ends as a FAILED run, never a `running` scan that never moves.
pub const MAX_CONSECUTIVE_DEFERRALS: usize = 30;

// Log one deferral line on entry and every Nth retry after it, instead of one per 2s tick.
const DEFERRAL_LOG_EVERY: usize = 10;

// Lives in the engine (not the DB): it describes this process's retry loop, and a restart legitimately starts the counts over.
pub struct Waits {
    hub: EventHub,
    unanswered: Mutex<Option<UnansweredWait>>,
    unconfigured: Mutex<Option<UnconfiguredWait>>,
}

struct UnansweredWait {
    unit: String,
    attempts: usize,
}

struct UnconfiguredWait {
    message: String,
    ticks: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestOfScan {
    Scanning,
    Finished,
    Waiting,
}

pub fn rest_of_scan(position: &ScanPosition) -> RestOfScan {
    if position.can_go_on() {
        RestOfScan::Scanning
    } else if position.only_waits() {
        RestOfScan::Waiting
    } else {
        RestOfScan::Finished
    }
}

// Reuses the existing `waiting_on` field rather than adding one — the operator's question is "is my whole scan stuck, or only this leg?", which is one sentence, not a new wire contract.
pub fn waiting_message(reasons: &[&str], rest: RestOfScan) -> String {
    let rest = match rest {
        RestOfScan::Scanning => "The other root folders are still being scanned.",
        RestOfScan::Finished => "No other root folder is left to scan.",
        RestOfScan::Waiting => "Every root folder is waiting on a missing setting.",
    };
    format!("{}. {rest}", reasons.join("; "))
}

impl Waits {
    pub const fn new(hub: EventHub) -> Self {
        Self {
            hub,
            unanswered: Mutex::new(None),
            unconfigured: Mutex::new(None),
        }
    }

    // Counts from one when a different unit defers (the previous one got past whatever stalled it).
    pub fn note_unanswered(&self, unit: &str, reason: &Unanswered) -> Result<(), ScanError> {
        let mut wait = lock(&self.unanswered);
        let attempts = wait
            .as_ref()
            .filter(|wait| wait.unit == unit)
            .map_or(1, |wait| wait.attempts + 1);
        *wait = Some(UnansweredWait {
            unit: unit.to_owned(),
            attempts,
        });
        drop(wait);

        let reason = reason.as_str();
        self.hub.set_scan_deferral(ScanDeferral {
            deferred: i64::try_from(attempts).unwrap_or(i64::MAX),
            waiting_on: Some(reason.to_owned()),
        });
        if attempts == 1 || attempts.is_multiple_of(DEFERRAL_LOG_EVERY) {
            tracing::warn!(
                unit = %crate::acquire::shared::sanitize_release_title(unit),
                attempts,
                reason,
                "[scan] unit deferred; the metadata provider did not answer",
            );
        }
        if MAX_CONSECUTIVE_DEFERRALS <= attempts {
            self.clear_unanswered_wait();
            return Err(ScanError::DeferralExhausted {
                unit: crate::acquire::shared::sanitize_release_title(unit).into_owned(),
                attempts,
                reason: reason.to_owned(),
            });
        }
        Ok(())
    }

    // Logged on **transition** only, never once per Nth tick: an unconfigured wait does not clear on its own, so a sampled line would repeat until the operator acted.
    pub fn note_unconfigured(&self, message: String) -> ScanDeferral {
        let mut wait = lock(&self.unconfigured);
        let ticks = wait
            .as_ref()
            .filter(|wait| wait.message == message)
            .map_or(1, |wait| wait.ticks + 1);
        *wait = Some(UnconfiguredWait {
            message: message.clone(),
            ticks,
        });
        drop(wait);

        if ticks == 1 {
            tracing::warn!(
                waiting_on = %message,
                "[scan] waiting on metadata settings that are not configured",
            );
        }
        ScanDeferral {
            deferred: i64::try_from(ticks).unwrap_or(i64::MAX),
            waiting_on: Some(message),
        }
    }

    // Another unit's verdict says nothing about the one still owed an answer, and clearing on it would reset the cap every time unrelated work landed — a wedged unit could then defer forever in bounded-looking bursts.
    pub fn note_verdict(&self, unit: &str) {
        let watched = lock(&self.unanswered)
            .as_ref()
            .is_some_and(|wait| wait.unit == unit);
        if watched {
            self.clear_unanswered_wait();
        }
    }

    pub fn clear_deferral(&self) {
        self.clear_unconfigured();
        self.clear_unanswered();
        self.hub.set_scan_deferral(ScanDeferral::default());
    }

    // Deliberately not [`Self::clear_deferral`]: the wait on a missing setting belongs to another root and is not this unit's to end, and tearing it down here would make the status leave and re-enter it every tick.
    fn clear_unanswered_wait(&self) {
        self.clear_unanswered();
        self.hub.set_scan_deferral(ScanDeferral::default());
    }

    pub fn clear_unanswered(&self) {
        *lock(&self.unanswered) = None;
    }

    pub fn clear_unconfigured(&self) {
        let was_waiting = lock(&self.unconfigured).take().is_some();
        if was_waiting {
            tracing::info!("[scan] no longer waiting on unconfigured metadata settings");
        }
    }
}

fn lock<Wait>(wait: &Mutex<Wait>) -> MutexGuard<'_, Wait> {
    wait.lock().unwrap_or_else(PoisonError::into_inner)
}
