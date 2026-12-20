#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::error::Error;
use std::fmt;
use std::path::PathBuf;

use cider_common::log_capture::LogCapture;
use cider_common::tracing as cider_tracing;
use tracing::field::Empty;

const SEPARATOR_THEN_ITS_ESCAPE_TEXT: &str = "a\u{2028}b\\u{2028}c";

// Its `Debug` writes the text unquoted and unescaped, so only the formatter escapes it.
struct RawDebug(&'static str);

impl fmt::Debug for RawDebug {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

#[derive(Debug)]
struct Outer(Inner);

impl fmt::Display for Outer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("outer\u{2028}failure\u{85}")
    }
}

impl Error for Outer {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&self.0)
    }
}

#[derive(Debug)]
struct Inner;

impl fmt::Display for Inner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("inner\u{202e}cause")
    }
}

impl Error for Inner {}

#[derive(Debug)]
struct TextError(&'static str);

impl fmt::Display for TextError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl Error for TextError {}

#[test]
fn a_str_message_is_written_escaped() {
    let capture = capture();
    let text: &str = "str\u{2028}message\u{202e}nel\u{85}marker-a";

    tracing::warn!(message = text);

    assert_eq!(
        r"log_escaping: str\u{2028}message\u{202e}nel\u{85}marker-a",
        rendered(capture, "marker-a"),
    );
}

#[test]
fn a_debug_field_is_written_escaped() {
    let capture = capture();

    tracing::warn!(item = ?RawDebug("Raw\u{2028}Debug\u{202e}\u{85}"), "marker-c");

    assert_eq!(
        r"log_escaping: marker-c item=Raw\u{2028}Debug\u{202e}\u{85}",
        rendered(capture, "marker-c"),
    );
}

#[test]
fn an_error_field_keeps_its_source_chain_written_escaped() {
    let capture = capture();
    let outer = Outer(Inner);
    let error: &(dyn Error + 'static) = &outer;

    tracing::warn!(error, "marker-d");

    assert_eq!(
        r"log_escaping: marker-d error=outer\u{2028}failure\u{85} error.sources=[inner\u{202e}cause]",
        rendered(capture, "marker-d"),
    );
}

#[test]
fn span_fields_are_written_escaped_at_creation_and_when_recorded() {
    let capture = capture();
    let span = tracing::warn_span!(
        "req",
        route = %"/a\u{2028}b\u{85}",
        later = Empty,
    );

    span.record("later", tracing::field::display("c\u{202e}d"));
    span.in_scope(|| tracing::warn!("marker-e"));

    assert_eq!(
        r"req{route=/a\u{2028}b\u{85} later=c\u{202e}d}: log_escaping: marker-e",
        rendered(capture, "marker-e"),
    );
}

#[test]
fn only_quoted_values_write_a_backslash_doubled() {
    let capture = capture();
    let path = PathBuf::from(SEPARATOR_THEN_ITS_ESCAPE_TEXT);
    let failure = TextError(SEPARATOR_THEN_ITS_ESCAPE_TEXT);
    let error: &(dyn Error + 'static) = &failure;

    tracing::warn!(
        name = SEPARATOR_THEN_ITS_ESCAPE_TEXT,
        path = ?path,
        item = ?RawDebug(SEPARATOR_THEN_ITS_ESCAPE_TEXT),
        shown = %SEPARATOR_THEN_ITS_ESCAPE_TEXT,
        error,
        "{SEPARATOR_THEN_ITS_ESCAPE_TEXT} marker-f",
    );

    assert_eq!(
        concat!(
            r"log_escaping: a\u{2028}b\u{2028}c marker-f",
            r#" name="a\u{2028}b\\u{2028}c" path="a\u{2028}b\\u{2028}c""#,
            r" item=a\u{2028}b\u{2028}c shown=a\u{2028}b\u{2028}c error=a\u{2028}b\u{2028}c",
        ),
        rendered(capture, "marker-f"),
        "the quoted &str and Path values double the backslash; the message, the Display, \
         plain-Debug and error values write it as it is, so there the separator and its escape \
         text read the same",
    );
}

#[test]
fn only_the_documented_format_characters_are_escaped() {
    let capture = capture();

    tracing::warn!(shown = %"a\u{2060}b\u{202e}c", "marker-g");

    assert_eq!(
        "log_escaping: marker-g shown=a\u{2060}b\\u{202e}c",
        rendered(capture, "marker-g"),
        "the bidi override is escaped and the word joiner, outside the escaped set, is written as \
         it is",
    );
}

fn capture() -> &'static LogCapture {
    LogCapture::global(&cider_tracing::default_filter_directives(
        "log_escaping",
        &[],
    ))
}

fn rendered(capture: &LogCapture, marker: &str) -> String {
    let text = capture.text();
    let line = text
        .lines()
        .find(|line| line.contains(marker))
        .unwrap_or_else(|| panic!("no captured line carries {marker}; log:\n{text}"));
    let plain = without_styling(line);
    let (_timestamp, rest) = plain.split_once(" WARN ").expect("a WARN line");
    rest.to_owned()
}

fn without_styling(text: &str) -> String {
    text.split('\u{1b}')
        .enumerate()
        .map(|(index, piece)| {
            if index == 0 {
                piece
            } else {
                piece.split_once('m').map_or("", |(_, rest)| rest)
            }
        })
        .collect()
}
