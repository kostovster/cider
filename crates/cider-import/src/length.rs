//! How long a video file really is.

use std::error::Error;
use std::io::{self, Write};
use std::path::Path;
use std::time::Duration;

use cider_common::redact;

use crate::fs::FileOpError;
use crate::settle::fingerprint::Program;
use crate::settle::{self, child};

/// The `ciderd` subcommand that reads a video file's length in a child
/// process, as `media-length -- <file>`.
pub const SUBCOMMAND: &str = "media-length";

// The digits of the longest count of milliseconds a `u64` holds.
const MAX_ANSWER_BYTES: u64 = 20;

/// Why a video file's length was not answered.
#[derive(Debug, thiserror::Error)]
pub enum AnswerError {
    #[error("the video file's length did not read")]
    Read(#[from] FileOpError),
    #[error("the length did not write")]
    Write(#[source] io::Error),
}

/// The length the video file at `path` states, read by `program` in a child
/// process.
///
/// `None` when the file states none cider reads, and when the child fails,
/// runs past 30 s or writes anything but a length.
pub async fn of(program: &Program, path: &Path) -> Option<Duration> {
    program
        .ask(SUBCOMMAND, &[], path, MAX_ANSWER_BYTES)
        .await
        .and_then(|output| from_wire(&output))
        .inspect_err(|failure| {
            let failure: &(dyn Error + 'static) = failure;
            tracing::warn!(
                file = %redact::log_excerpt(&path.to_string_lossy()),
                error = failure,
                "the video length's child process gave no length; read as none",
            );
        })
        .ok()
        .flatten()
}

/// Writes the length the video file at `path` states to `out`, in
/// milliseconds, or nothing when it states none cider reads.
///
/// # Errors
/// When the read does not complete or `out` does not take the bytes.
pub async fn answer<W>(path: &Path, mut out: W) -> Result<(), AnswerError>
where
    W: Write,
{
    let length = settle::media_length(path).await?;
    let written = length.map_or_else(String::new, |length| length.as_millis().to_string());
    out.write_all(written.as_bytes())
        .and_then(|()| out.flush())
        .map_err(AnswerError::Write)
}

fn from_wire(output: &[u8]) -> Result<Option<Duration>, child::Failure> {
    if output.is_empty() {
        return Ok(None);
    }
    std::str::from_utf8(output)
        .ok()
        .and_then(|digits| digits.parse().ok())
        .map(Duration::from_millis)
        .map(Some)
        .ok_or(child::Failure::Malformed)
}
