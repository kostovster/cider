//! Tracing-subscriber bootstrap. One call per process.
//!
//! Idempotent — calling it more than once is a no-op.

use std::error::Error;
use std::fmt::{self, Write as _};

use tracing::Subscriber;
use tracing::field::{Field, Visit};
use tracing_subscriber::field::{MakeVisitor, VisitFmt, VisitOutput};
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::fmt::format::{DefaultVisitor, FmtSpan, Writer};
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Layer};
use tracing_subscriber::{layer::SubscriberExt, registry};

use crate::redact;

// A bare-level directive: without one an `EnvFilter` disables every target it
// has no directive for, so an unlisted crate's errors and panic reports would
// never reach the log.
const UNLISTED_TARGET_LEVEL: &str = "warn";
const DEFAULT_LEVEL: &str = "info";

/// The directives ciderd's production log filter adds to the default.
pub const CIDERD_FILTER_DIRECTIVES: &[&str] = &[
    "cider_api=warn",
    // Its INFO lines say what an operator file delete removed and which release
    // it blocklisted.
    "cider_api::file_delete=info",
    // Its INFO lines say what a request taken back removed.
    "cider_api::request_routes::take_back=info",
    // Its INFO line names each library file a title delete removes.
    "cider_import::fs=info",
    // Its INFO lines say what the boot album folder split plans and moves.
    "cider_import::music::folder_split=info",
    // Its INFO lines say what the boot re-judge of recorded album files plans,
    // and each file it leaves on its track at every start.
    "cider_import::music::rejudge=info",
    // Its INFO lines name each song whose own title names another song of its
    // album, which takes the album's names alone.
    "cider_import::music::tagging=info",
    // Its INFO lines name each album the tidy-up of the music folders moves and
    // each old name it finishes for a stopped run.
    "cider_import::music::tidy=info",
    // Its INFO lines name each file the boot pass over unrecorded album files
    // records, and each it leaves at a missing track's name with the reason.
    "cider_import::music::unrecorded=info",
    // Its INFO lines name each file the TV import or the boot re-file puts on
    // the episode its title names, and what the re-file plans and refuses.
    "cider_import::tv=info",
    "cider_search=info",
    // lofty WARNs each recoverable tag defect, once per file it reads; none of
    // it is operator signal, and an ERROR still passes.
    "lofty=error",
];

// The field `tracing`'s macros record an event's message under.
const MESSAGE_FIELD: &str = "message";
// `DefaultVisitor::new`'s `is_empty`: no field precedes the first one.
const NO_FIELD_WRITTEN_YET: bool = true;

/// Build the production default `EnvFilter` directive string.
///
/// Every target logs at WARN and above; the calling crate sits at INFO
/// alongside `tower_http=info`, extended with each caller-supplied directive
/// (comma-separated), which can raise or lower any target from there.
pub fn default_filter_directives(crate_name: &str, extra: &[&str]) -> String {
    let mut directives =
        format!("{UNLISTED_TARGET_LEVEL},{crate_name}={DEFAULT_LEVEL},tower_http={DEFAULT_LEVEL}");
    for directive in extra {
        directives.push(',');
        directives.push_str(directive);
    }
    directives
}

/// Initialise the global tracing subscriber.
///
/// The default filter is [`default_filter_directives`] over `crate_name` and
/// `extra` (e.g. `init("ciderd", &["cider_api=warn"])`); `RUST_LOG`, when set,
/// fully replaces it. Returns whether a new subscriber was actually installed;
/// `false` indicates a subscriber was already present (test runs, repeated
/// init).
pub fn init(crate_name: &str, extra: &[&str]) -> bool {
    let default = default_filter_directives(crate_name, extra);
    let env_filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default));
    registry()
        .with(env_filter)
        .with(fmt_layer(std::io::stdout))
        .try_init()
        .is_ok()
}

/// The formatting layer of the process subscriber, writing each line to `make_writer`.
///
/// In the message and every field value, of an event or its spans, control
/// characters, line and paragraph separators, bidi controls and marks, the
/// zero-width U+200B–U+200D and the BOM are written as escapes (`\u{2028}`);
/// other format characters (U+2060) are written as they are. An error field
/// keeps its `<field>.sources=[…]` chain, escaped the same way.
pub(crate) fn fmt_layer<S, W>(make_writer: W) -> impl Layer<S> + use<S, W>
where
    S: Subscriber + for<'span> LookupSpan<'span>,
    W: for<'writer> MakeWriter<'writer> + Send + Sync + 'static,
{
    tracing_subscriber::fmt::layer()
        .fmt_fields(EscapingFields)
        .with_target(true)
        .with_thread_ids(false)
        .with_thread_names(false)
        .with_span_events(FmtSpan::NONE)
        .with_writer(make_writer)
}

// The default field format, every value escaped as `fmt_layer` documents.
struct EscapingFields;

impl<'writer> MakeVisitor<Writer<'writer>> for EscapingFields {
    type Visitor = EscapingVisitor<'writer>;

    fn make_visitor(&self, target: Writer<'writer>) -> Self::Visitor {
        EscapingVisitor(DefaultVisitor::new(target, NO_FIELD_WRITTEN_YET))
    }
}

struct EscapingVisitor<'writer>(DefaultVisitor<'writer>);

impl Visit for EscapingVisitor<'_> {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.0.record_debug(field, &Escaped(value));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == MESSAGE_FIELD {
            self.record_debug(field, &format_args!("{value}"));
        } else {
            self.record_debug(field, &value);
        }
    }

    fn record_error(&mut self, field: &Field, value: &(dyn Error + 'static)) {
        self.0.record_error(field, &EscapedError::of(value));
    }
}

impl VisitOutput<fmt::Result> for EscapingVisitor<'_> {
    fn finish(self) -> fmt::Result {
        self.0.finish()
    }
}

impl VisitFmt for EscapingVisitor<'_> {
    fn writer(&mut self) -> &mut dyn fmt::Write {
        self.0.writer()
    }
}

// A value whose `Debug` rendering writes each `redact::needs_log_escape`
// character as its escape.
struct Escaped<'value>(&'value dyn fmt::Debug);

impl fmt::Debug for Escaped<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(EscapingWriter(f), "{:?}", self.0)
    }
}

struct EscapingWriter<'out, 'formatter>(&'out mut fmt::Formatter<'formatter>);

impl fmt::Write for EscapingWriter<'_, '_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        text.split_inclusive(redact::needs_log_escape)
            .try_for_each(|piece| {
                match piece
                    .char_indices()
                    .next_back()
                    .filter(|&(_at, c)| redact::needs_log_escape(c))
                {
                    Some((at, c)) => self
                        .0
                        .write_str(&piece[..at])
                        .and_then(|()| fmt::Display::fmt(&c.escape_default(), self.0)),
                    None => self.0.write_str(piece),
                }
            })
    }
}

// An error chain whose every message is escaped as `fmt_layer` documents, owned
// so the stock visitor can render it with its source list.
#[derive(Debug)]
struct EscapedError {
    message: String,
    source: Option<Box<Self>>,
}

impl EscapedError {
    fn of(error: &(dyn Error + 'static)) -> Self {
        Self {
            message: format!("{:?}", Escaped(&format_args!("{error}"))),
            source: error.source().map(|source| Box::new(Self::of(source))),
        }
    }
}

impl fmt::Display for EscapedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl Error for EscapedError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.source
            .as_deref()
            .map(|source| -> &(dyn Error + 'static) { source })
    }
}

#[cfg(test)]
mod test {
    use super::init;

    #[test]
    fn init_is_idempotent_within_a_process() {
        // First call may succeed or fail depending on test ordering;
        // second call must NOT panic and must return false.
        let _ = init("test_crate", &[]);
        assert!(!init("test_crate", &[]));
    }
}
