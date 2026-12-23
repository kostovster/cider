//! Running a test bound by file permissions, as cider runs.

#![allow(clippy::expect_used)]

use std::future::Future;

use rustix::thread::{self, CapabilitySet};

/// Run `work` on a thread that file permissions bind even when the tests run as
/// root, and return what it returns. A folder `work` locks must be unlocked
/// before its owner deletes it.
///
/// # Panics
/// When the thread, its runtime or `work` fails.
pub fn as_plain_user<F, W>(work: F) -> W::Output
where
    F: FnOnce() -> W + Send,
    W: Future,
    W::Output: Send,
{
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                let mut held =
                    thread::capabilities(None).expect("a thread may read its capabilities");
                let past_permissions = CapabilitySet::DAC_OVERRIDE | CapabilitySet::DAC_READ_SEARCH;
                held.effective.remove(past_permissions);
                // `access` answers root by what it may still take up.
                held.permitted.remove(past_permissions);
                thread::set_capabilities(None, held).expect("a thread may drop its capabilities");
                // The blocking pool's threads start from this one, so they are bound too.
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("a runtime starts")
                    .block_on(work())
            })
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    })
}
