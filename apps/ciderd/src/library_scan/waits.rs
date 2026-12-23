//! What a running library scan waits for: a metadata provider that does not
//! answer, and a setting that is missing.

use cider_api::ScanDeferral;

use super::position::ScanPosition;
use super::{LibraryScanEngine, MAX_CONSECUTIVE_DEFERRALS, ScanError};

// Log one deferral line on entry and every Nth retry after it, instead of one per 2s tick.
const DEFERRAL_LOG_EVERY: usize = 10;

// Lives in the engine (not the DB): it describes this process's retry loop, and a restart legitimately starts the counts over.
#[derive(Debug, Default)]
pub struct DeferralWatch {
    unit: Option<String>,
    attempts: usize,
    // Held so the wait can be logged on transition rather than on a repeating sample.
    waiting: Option<String>,
    waiting_ticks: usize,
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

impl LibraryScanEngine {
    // Resets when a different unit defers (the previous one got past whatever stalled it).
    pub(super) fn note_unanswered(&self, unit: &str, reason: &str) -> Result<(), ScanError> {
        let mut watch = match self.deferrals.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if watch.unit.as_deref() != Some(unit) {
            watch.unit = Some(unit.to_owned());
            watch.attempts = 0;
        }
        watch.attempts += 1;
        let attempts = watch.attempts;
        drop(watch);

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
    pub(super) fn note_unconfigured(&self, message: String) -> ScanDeferral {
        let mut watch = match self.deferrals.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let entered = watch.waiting.as_deref() != Some(message.as_str());
        if entered {
            watch.waiting = Some(message.clone());
            watch.waiting_ticks = 0;
        }
        watch.waiting_ticks += 1;
        let ticks = watch.waiting_ticks;
        drop(watch);

        if entered {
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
    pub(super) fn note_verdict(&self, unit: &str) {
        let watched = match self.deferrals.lock() {
            Ok(guard) => guard.unit.as_deref() == Some(unit),
            Err(poisoned) => poisoned.into_inner().unit.as_deref() == Some(unit),
        };
        if watched {
            self.clear_unanswered_wait();
        }
    }

    pub(super) fn clear_deferral(&self) {
        self.clear_unconfigured();
        self.clear_unanswered();
        self.hub.set_scan_deferral(ScanDeferral::default());
    }

    // Deliberately not [`Self::clear_deferral`]: the wait on a missing setting belongs to another root and is not this unit's to end, and tearing it down here would make the status leave and re-enter it every tick.
    fn clear_unanswered_wait(&self) {
        self.clear_unanswered();
        self.hub.set_scan_deferral(ScanDeferral::default());
    }

    pub(super) fn clear_unanswered(&self) {
        let mut watch = match self.deferrals.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        watch.unit = None;
        watch.attempts = 0;
    }

    pub(super) fn clear_unconfigured(&self) {
        let mut watch = match self.deferrals.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let was_waiting = watch.waiting.take().is_some();
        watch.waiting_ticks = 0;
        drop(watch);

        if was_waiting {
            tracing::info!("[scan] no longer waiting on unconfigured metadata settings");
        }
    }
}
