//! URL redaction for error messages, logs, and persisted text.
//!
//! Lives in `cider-common` rather than `cider-http` because the persistence
//! layer needs it and may not depend on the HTTP layer.

use std::ops::ControlFlow;

// Marker substituted for a dropped query string so a reader can tell a redaction happened rather than the URL simply having no query.
const REDACTED_QUERY: &str = "?<redacted>";
const REDACTED_USERINFO: &str = "<redacted>@";
const SCHEME_AUTHORITY_SEP: &str = "://";
// Marker substituted for a dropped path so a reader can tell the URL was cut back to its origin rather than having addressed the host's root.
const REDACTED_PATH: &str = "/<redacted>";
const MAX_LOG_EXCERPT_CHARS: usize = 512;
const TRUNCATION_MARKER: &str = "…";

/// Return a display-safe form of `raw`: the scheme + host + path only.
///
/// The query is dropped (replaced by `?<redacted>` when one was present), the
/// fragment is dropped, and any userinfo (`user:pass@`) is replaced by
/// `<redacted>@`.
///
/// Works on any string, including one that does not parse as a URL.
///
/// **Not redacted:** a credential embedded in a *path segment*
/// (`…/dl/<passkey>/file.torrent`). A future
/// caller whose credentials live in the path must not rely on this helper.
#[must_use]
pub fn redact_url_for_display(raw: &str) -> String {
    let no_query = raw.find(['?', '#']).map_or_else(
        || raw.to_owned(),
        |index| {
            let base = &raw[..index];
            if raw[index..].starts_with('?') {
                format!("{base}{REDACTED_QUERY}")
            } else {
                base.to_owned()
            }
        },
    );
    redact_userinfo(&no_query)
}

/// Return `raw` cut back to its origin: scheme + authority, with the path,
/// query, fragment, and userinfo all dropped.
///
/// A dropped path is replaced by `/<redacted>` so its absence is legible. A
/// string with no `scheme://` authority is returned as
/// [`redact_url_for_display`] leaves it.
#[must_use]
pub fn redact_url_to_origin(raw: &str) -> String {
    let scrubbed = redact_url_for_display(raw);
    let Some(authority_start) = scrubbed.find(SCHEME_AUTHORITY_SEP) else {
        return scrubbed;
    };
    let authority_at = authority_start + SCHEME_AUTHORITY_SEP.len();
    scrubbed[authority_at..].find('/').map_or_else(
        || scrubbed.clone(),
        |path| format!("{}{REDACTED_PATH}", &scrubbed[..authority_at + path]),
    )
}

/// Return `text` shaped for one log field, on one line and bounded.
///
/// Every control character is escaped (`\n`, `\r`, `\t`, `\u{1b}`), as are the
/// Unicode line and paragraph separators and the invisible format characters
/// that reorder or hide text (bidi embeddings, overrides and isolates,
/// zero-width characters, the byte-order mark), so the text stays on its log
/// line and reads as written. The rendered text — escapes included — is cut to
/// at most 512 characters, never inside an escape, and a cut is marked with
/// `…`.
#[must_use]
pub fn log_excerpt(text: &str) -> String {
    bounded_log_text(text, MAX_LOG_EXCERPT_CHARS)
}

/// [`log_excerpt`] under a caller-chosen cap on rendered characters, for a
/// value with a tighter bound than outside text in general (a request path or
/// method).
pub(crate) fn bounded_log_text(text: &str, max_chars: usize) -> String {
    let rendered = text
        .chars()
        .try_fold((String::new(), 0_usize), |(mut out, width), c| {
            let escape = needs_log_escape(c).then(|| c.escape_default());
            let piece_width = escape.as_ref().map_or(1, ExactSizeIterator::len);
            if max_chars < width + piece_width {
                ControlFlow::Break(out)
            } else {
                match escape {
                    Some(escaped) => out.extend(escaped),
                    None => out.push(c),
                }
                ControlFlow::Continue((out, width + piece_width))
            }
        });
    match rendered {
        ControlFlow::Continue((whole, _width)) => whole,
        ControlFlow::Break(cut) => cut + TRUNCATION_MARKER,
    }
}

/// Whether `c` is rendered as an escape in log text: a control character, a
/// Unicode line or paragraph separator, or an invisible format character that
/// reorders or hides the text around it — the Arabic letter mark, the
/// zero-width characters and directional marks (U+200B–U+200F), the bidi
/// embeddings and overrides (U+202A–U+202E), the bidi isolates
/// (U+2066–U+2069), and the byte-order mark.
pub(crate) fn needs_log_escape(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{061c}'
                | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2066}'..='\u{2069}'
                | '\u{feff}'
        )
}

fn redact_userinfo(scrubbed: &str) -> String {
    let Some(authority_start) = scrubbed.find(SCHEME_AUTHORITY_SEP) else {
        return scrubbed.to_owned();
    };
    let authority_at = authority_start + SCHEME_AUTHORITY_SEP.len();
    let authority = &scrubbed[authority_at..];
    // Userinfo ends at `@`, but only when that `@` precedes the host/path — an
    // `@` after the first `/` is part of the path, not userinfo.
    let path_start = authority.find('/').unwrap_or(authority.len());
    authority[..path_start].find('@').map_or_else(
        || scrubbed.to_owned(),
        |at| {
            let prefix = &scrubbed[..authority_at];
            let after_userinfo = &authority[at + '@'.len_utf8()..];
            format!("{prefix}{REDACTED_USERINFO}{after_userinfo}")
        },
    )
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::{MAX_LOG_EXCERPT_CHARS, log_excerpt, redact_url_for_display, redact_url_to_origin};

    const SECRET: &str = "supersecretapikey";

    #[test]
    fn drops_the_query_carrying_a_credential() {
        let redacted = redact_url_for_display(&format!(
            "https://tracker.example/dl/file.torrent?apikey={SECRET}"
        ));
        assert!(
            !redacted.contains(SECRET),
            "the apikey must be gone: {redacted}"
        );
        assert_eq!(
            "https://tracker.example/dl/file.torrent?<redacted>",
            redacted
        );
    }

    #[test]
    fn keeps_scheme_host_and_path() {
        let redacted = redact_url_for_display("https://tracker.example:8443/a/b/c?x=1");
        assert_eq!("https://tracker.example:8443/a/b/c?<redacted>", redacted);
    }

    #[test]
    fn url_without_a_query_is_returned_unchanged() {
        let redacted = redact_url_for_display("https://tracker.example/dl/file.torrent");
        assert_eq!("https://tracker.example/dl/file.torrent", redacted);
    }

    #[test]
    fn fragment_is_dropped_without_a_redacted_marker() {
        let redacted = redact_url_for_display("https://tracker.example/page#section");
        assert_eq!("https://tracker.example/page", redacted);
    }

    #[test]
    fn unparseable_input_with_a_query_still_drops_the_query() {
        let redacted = redact_url_for_display(&format!("not a url ?apikey={SECRET}"));
        assert!(
            !redacted.contains(SECRET),
            "the apikey must be gone: {redacted}"
        );
    }

    #[test]
    fn drops_userinfo_credentials() {
        let redacted = redact_url_for_display(&format!(
            "https://user:{SECRET}@tracker.example/dl/file.torrent"
        ));
        assert!(
            !redacted.contains(SECRET),
            "the userinfo password must be gone: {redacted}"
        );
        assert_eq!(
            "https://<redacted>@tracker.example/dl/file.torrent",
            redacted
        );
    }

    #[test]
    fn drops_userinfo_and_query_together() {
        let redacted = redact_url_for_display(&format!(
            "https://user:{SECRET}@tracker.example/dl?apikey={SECRET}"
        ));
        assert!(
            !redacted.contains(SECRET),
            "both credentials must be gone: {redacted}"
        );
        assert_eq!("https://<redacted>@tracker.example/dl?<redacted>", redacted);
    }

    #[test]
    fn origin_form_drops_a_path_embedded_credential() {
        // A private tracker announces at `…/<passkey>/announce` as readily as it
        // does at `…?passkey=…`, and the display form deliberately keeps paths.
        let redacted =
            redact_url_to_origin(&format!("https://tracker.example/{SECRET}/announce?x=1"));
        assert!(
            !redacted.contains(SECRET),
            "the path passkey must be gone: {redacted}"
        );
        assert_eq!("https://tracker.example/<redacted>", redacted);
    }

    #[test]
    fn origin_form_keeps_a_pathless_url_and_drops_userinfo() {
        assert_eq!(
            "https://tracker.example:8443",
            redact_url_to_origin("https://tracker.example:8443")
        );
        assert_eq!(
            "https://<redacted>@tracker.example/<redacted>",
            redact_url_to_origin(&format!("https://user:{SECRET}@tracker.example/a/b"))
        );
    }

    #[test]
    fn origin_form_leaves_authority_less_text_alone() {
        assert_eq!("plain prose", redact_url_to_origin("plain prose"));
    }

    #[test]
    fn an_at_sign_in_the_path_is_not_treated_as_userinfo() {
        // The `@` is in the path, not the authority — the host must be kept.
        let redacted = redact_url_for_display("https://tracker.example/dl/u@v/file.torrent");
        assert_eq!("https://tracker.example/dl/u@v/file.torrent", redacted);
    }

    #[test]
    fn log_excerpt_escapes_line_breaks_and_control_characters() {
        let excerpt = log_excerpt("a\nb\r\nc\td\u{1b}[31me\u{2028}f");
        assert_eq!(r"a\nb\r\nc\td\u{1b}[31me\u{2028}f", excerpt);
    }

    #[test]
    fn log_excerpt_keeps_ordinary_text_verbatim() {
        let text = r#"upstream 502 Bad Gateway: <html lang="en">café \ "quoted"</html>"#;
        assert_eq!(text, log_excerpt(text));
    }

    #[test]
    fn log_excerpt_keeps_text_at_the_cap_whole() {
        let text = "x".repeat(MAX_LOG_EXCERPT_CHARS);
        assert_eq!(text, log_excerpt(&text));
    }

    #[test]
    fn log_excerpt_cuts_text_past_the_cap_and_marks_the_cut() {
        let text = "x".repeat(MAX_LOG_EXCERPT_CHARS + 1);
        assert_eq!(
            format!("{}…", "x".repeat(MAX_LOG_EXCERPT_CHARS)),
            log_excerpt(&text)
        );
    }

    #[test]
    fn log_excerpt_escapes_bidi_and_zero_width_characters() {
        let excerpt =
            log_excerpt("a\u{202a}b\u{202e}c\u{2066}d\u{2069}e\u{200b}f\u{200f}g\u{61c}h\u{feff}i");
        assert_eq!(
            r"a\u{202a}b\u{202e}c\u{2066}d\u{2069}e\u{200b}f\u{200f}g\u{61c}h\u{feff}i",
            excerpt
        );
    }

    #[test]
    fn log_excerpt_caps_the_rendered_text_escapes_included() {
        let excerpt = log_excerpt(&"\u{1b}".repeat(200));
        assert_eq!(format!("{}…", r"\u{1b}".repeat(85)), excerpt);
    }

    #[test]
    fn log_excerpt_counts_characters_not_bytes() {
        let text = "é".repeat(MAX_LOG_EXCERPT_CHARS + 88);
        assert_eq!(
            format!("{}…", "é".repeat(MAX_LOG_EXCERPT_CHARS)),
            log_excerpt(&text)
        );
    }
}
