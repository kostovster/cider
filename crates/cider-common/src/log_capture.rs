//! One process-global log capture for tests that assert on what reaches the
//! log. Behind the `test-util` feature, so no production build carries it.
//!
//! Isolation contract: tracing allows one global subscriber per process, and a
//! test binary is one process, so every test in a binary shares this capture —
//! installed once, with one filter — and its buffer holds every test's lines.
//! Each test must emit, and match on, a marker string unique to it, and never
//! assert on the buffer as a whole. A thread-local subscriber is no way out: it
//! loses events to tracing's globally cached callsite interest when the suite
//! runs in parallel.

use std::io::Write;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::util::SubscriberInitExt as _;

// The binary whose production filter the ciderd capture installs.
const CIDERD_CRATE: &str = "ciderd";

type Buffer = Arc<Mutex<Vec<u8>>>;

static CAPTURE: OnceLock<LogCapture> = OnceLock::new();

/// Every line the fmt layer rendered in this test binary, under one filter.
pub struct LogCapture {
    directives: String,
    buffer: Buffer,
}

impl LogCapture {
    /// The capture for this test binary, installed on first use as the global
    /// subscriber: filtered by `directives`, rendering lines like production.
    ///
    /// # Panics
    /// When `directives` differ from the ones the first caller installed — one
    /// binary has one filter, and silently ignoring a different one would have
    /// the asking test assert against the wrong view — or when another global
    /// subscriber is already installed.
    pub fn global(directives: &str) -> &'static Self {
        let capture = CAPTURE.get_or_init(|| Self::install(directives));
        assert_eq!(
            capture.directives, directives,
            "a test binary has one log capture, installed with one filter",
        );
        capture
    }

    /// The capture for this test binary, filtered as ciderd filters its log.
    ///
    /// # Panics
    /// When this binary's capture was installed with another filter, or when
    /// another global subscriber is already installed.
    pub fn ciderd() -> &'static Self {
        Self::global(&crate::tracing::default_filter_directives(
            CIDERD_CRATE,
            crate::tracing::CIDERD_FILTER_DIRECTIVES,
        ))
    }

    /// Everything captured so far.
    #[must_use]
    pub fn text(&self) -> String {
        let bytes = self.buffer.lock().unwrap_or_else(PoisonError::into_inner);
        String::from_utf8_lossy(&bytes).into_owned()
    }

    /// Whether one captured line contains every one of `needles`.
    #[must_use]
    pub fn has_line_with(&self, needles: &[&str]) -> bool {
        self.text()
            .lines()
            .any(|line| needles.iter().all(|needle| line.contains(needle)))
    }

    fn install(directives: &str) -> Self {
        let buffer: Buffer = Arc::new(Mutex::new(Vec::new()));
        let layer = crate::tracing::fmt_layer(BufferWriter(Arc::clone(&buffer)));
        tracing_subscriber::registry()
            .with(EnvFilter::new(directives))
            .with(layer)
            .init();
        Self {
            directives: directives.to_owned(),
            buffer,
        }
    }
}

#[derive(Clone)]
struct BufferWriter(Buffer);

impl<'writer> MakeWriter<'writer> for BufferWriter {
    type Writer = BufferSink;

    fn make_writer(&'writer self) -> Self::Writer {
        BufferSink(Arc::clone(&self.0))
    }
}

struct BufferSink(Buffer);

impl Write for BufferSink {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
