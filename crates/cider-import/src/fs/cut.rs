//! Watching the file steps of some work, and ending it between two of them as
//! a killed process ends it, failing one, or doing something else in between.

use std::cell::RefCell;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::sync::Notify;

use super::FileOpError;

struct Cut {
    // What each step so far worked on.
    taken: Vec<PathBuf>,
    at: usize,
    end: End,
}

#[derive(Clone)]
enum End {
    Stop(Arc<Notify>),
    Fail,
    Full,
    Meanwhile(Arc<dyn Fn() + Send + Sync>),
}

thread_local! {
    static CUT: RefCell<Option<Cut>> = const { RefCell::new(None) };
}

/// Run `work` for `steps` file steps and drop it before the next one, so
/// nothing of it runs any further; `None` when it was cut off so. Its runtime
/// must poll it on the calling thread alone.
pub async fn after<W>(steps: usize, work: W) -> Option<W::Output>
where
    W: Future,
{
    let reached = Arc::new(Notify::new());
    begin(steps, End::Stop(Arc::clone(&reached)));
    let ended = tokio::select! {
        biased;
        output = work => Some(output),
        () = reached.notified() => None,
    };
    CUT.set(None);
    ended
}

/// Run `work` to its end, the file step after its first `steps` answering that
/// the disk failed instead of being done.
pub async fn failing<W>(steps: usize, work: W) -> W::Output
where
    W: Future,
{
    begin(steps, End::Fail);
    let output = work.await;
    CUT.set(None);
    output
}

/// Run `work` to its end, the file step after its first `steps` answering that
/// the disk has no space left.
pub async fn full<W>(steps: usize, work: W) -> W::Output
where
    W: Future,
{
    begin(steps, End::Full);
    let output = work.await;
    CUT.set(None);
    output
}

/// Run `work` to its end, somebody else doing `other` between its first `steps`
/// file steps and the next.
pub async fn meanwhile<O, W>(steps: usize, other: O, work: W) -> W::Output
where
    O: Fn() + Send + Sync + 'static,
    W: Future,
{
    begin(steps, End::Meanwhile(Arc::new(other)));
    let output = work.await;
    CUT.set(None);
    output
}

/// What each file step of `work`, run to its end, worked on.
pub async fn trace_of<W>(work: W) -> Vec<PathBuf>
where
    W: Future,
{
    begin(usize::MAX, End::Fail);
    work.await;
    CUT.take().map_or_else(Vec::new, |cut| cut.taken)
}

/// How many file steps `work` takes, run to its end.
pub async fn steps_of<W>(work: W) -> usize
where
    W: Future,
{
    trace_of(work).await.len()
}

fn begin(at: usize, end: End) {
    CUT.set(Some(Cut {
        taken: Vec::new(),
        at,
        end,
    }));
}

/// The start of one file step on `path`; it never returns once the work is cut
/// off.
///
/// # Errors
/// [`FileOpError::Io`] when this is the step that fails.
pub async fn step(path: &Path) -> Result<(), FileOpError> {
    let end = CUT.with_borrow_mut(|cut| {
        cut.as_mut().and_then(|cut| {
            let reached = cut.taken.len() == cut.at;
            cut.taken.push(path.to_path_buf());
            reached.then(|| cut.end.clone())
        })
    });
    match end {
        None => Ok(()),
        Some(End::Fail) => Err(FileOpError::from_io(path, io::Error::other("cut off"))),
        Some(End::Full) => Err(FileOpError::NoSpace {
            path: path.display().to_string(),
        }),
        Some(End::Stop(reached)) => {
            reached.notify_one();
            std::future::pending().await
        }
        Some(End::Meanwhile(other)) => {
            other();
            Ok(())
        }
    }
}
