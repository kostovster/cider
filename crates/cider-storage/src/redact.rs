//! Bounding and redacting text cider did not author, before it is persisted.
//!
//! A retirement records the download client's error text, which cider neither
//! wrote nor bounded, into `grab_history.failure_reason`,
//! `download_blocklist.reason`, and the per-child `Failed` history rows. On a
//! private tracker that text routinely quotes the announce URL back, query
//! string and account passkey included.
//!
//! [`ClientReportedError`] carries that guarantee in the type: its only
//! constructor sanitises, so every string derived from one is already redacted
//! and bounded however its holder composes it.
//!
//! Every write boundary that persists such text sanitises again, unconditionally,
//! so a caller that never went through the type is covered too. The transform is
//! idempotent, so a value checked at both points reads the same — which the
//! per-child failure dedup relies on, since it compares a composed value against
//! the stored column.

use std::fmt;

use cider_common::redact;

// The length is the client's choice, not cider's: qBittorrent will hand back a whole tracker response body.
const FAILURE_REASON_MAX_CHARS: usize = 500;

const SCHEME_AUTHORITY_SEP: &str = "://";

// A token containing one is redacted whatever its shape: a client quotes back whatever it was handed, and that is not always a well-formed URL.
const CREDENTIAL_PARAMS: &[&str] = &[
    "passkey=",
    "apikey=",
    "api_key=",
    "authkey=",
    "torrent_pass=",
];

const CREDENTIAL_TOKEN_REDACTED: &str = "<redacted>";

// It is always its **own** whitespace-separated token, never glued onto the last kept one. The fold runs a second time at the write boundary, and a marker fused onto a URL-shaped token would be re-read as part of that URL and rewritten.
const TRUNCATION_MARKER: &str = "…";

/// Sanitise a download client's verbatim error text for storage.
///
/// Every URL-shaped token is cut back to its origin — query, fragment, userinfo,
/// and **path** all dropped — because a tracker refusal quotes its announce URL
/// back and a private tracker's passkey sits in the path as readily as in the
/// query. The host survives, which is the part that identifies which tracker
/// refused. A token that is not URL-shaped but names a credential parameter
/// is dropped whole. The result is then capped.
///
/// Whitespace runs collapse to single spaces as a side effect.
///
/// **The transform is idempotent for every input**.
pub fn sanitize_failure_reason(raw: &str) -> String {
    let folded = raw
        .split_whitespace()
        .map(fold_token)
        .collect::<Vec<_>>()
        .join(" ");
    cap_at_token_boundary(folded)
}

fn fold_token(token: &str) -> String {
    if token.contains(SCHEME_AUTHORITY_SEP) {
        redact::redact_url_to_origin(token)
    } else if carries_credential_param(token) {
        CREDENTIAL_TOKEN_REDACTED.to_owned()
    } else {
        token.to_owned()
    }
}

// A single token too long to keep is char-cut instead — but only when the fold does not rewrite it, since a partial URL is precisely what the second fold would rewrite.
fn cap_at_token_boundary(folded: String) -> String {
    if folded.chars().count() <= FAILURE_REASON_MAX_CHARS {
        return folded;
    }
    // Room for the separating space and the marker itself.
    let budget = FAILURE_REASON_MAX_CHARS.saturating_sub(TRUNCATION_MARKER.chars().count() + 1);
    let mut kept = String::new();
    let mut length = 0_usize;
    for token in folded.split_whitespace() {
        let width = token.chars().count() + usize::from(!kept.is_empty());
        if budget < length + width {
            break;
        }
        if !kept.is_empty() {
            kept.push(' ');
        }
        kept.push_str(token);
        length += width;
    }
    if kept.is_empty() {
        let head = folded.split_whitespace().next().unwrap_or_default();
        if is_rewritten_by_fold(head) {
            return TRUNCATION_MARKER.to_owned();
        }
        kept = head.chars().take(budget).collect();
    }
    format!("{kept} {TRUNCATION_MARKER}")
}

// A partial cut of such a token is unsafe to keep: the second fold re-reads the fragment and rewrites it again, so the value never settles.
fn is_rewritten_by_fold(token: &str) -> bool {
    token.contains(SCHEME_AUTHORITY_SEP) || carries_credential_param(token)
}

fn carries_credential_param(token: &str) -> bool {
    let lowered = token.to_ascii_lowercase();
    CREDENTIAL_PARAMS
        .iter()
        .any(|param| lowered.contains(param))
}

/// Error text a download client authored, made safe to persist at construction.
///
/// The inner string is private and [`Self::new`] is the only way in, so holding
/// one of these *is* the evidence that the text was redacted and bounded. Every
/// sentence composed from it — a retirement reason, a blocklist entry, a
/// per-child history detail — inherits that, which is what makes an
/// unsanitised write of client text unrepresentable rather than merely absent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientReportedError(String);

impl ClientReportedError {
    /// Sanitise `raw` and wrap it.
    #[must_use]
    pub fn new(raw: &str) -> Self {
        Self(sanitize_failure_reason(raw))
    }

    /// The sanitised text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ClientReportedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::{ClientReportedError, FAILURE_REASON_MAX_CHARS, sanitize_failure_reason};

    #[test]
    fn a_stored_failure_reason_cuts_urls_back_to_their_origin() {
        // A private tracker quotes the announce URL back on a refusal, and the
        // passkey sits in the query on some trackers and in the path on others —
        // the one credential this schema would otherwise hold in plain text.
        assert_eq!(
            "tracker refused: https://tracker.example/<redacted> (403)",
            sanitize_failure_reason(
                "tracker refused: https://tracker.example/announce?passkey=s3cr3t&uid=9 (403)"
            )
        );
        assert_eq!(
            "dead: https://tracker.example/<redacted>",
            sanitize_failure_reason("dead: https://tracker.example/s3cr3t/announce")
        );
        assert_eq!(
            "auth: https://<redacted>@tracker.example",
            sanitize_failure_reason("auth: https://user:s3cr3t@tracker.example")
        );
        // A client quotes back whatever it was handed, which is not always a
        // well-formed URL — the parameter name is the signal, not the syntax.
        assert_eq!(
            "rejected: <redacted> &uid=9",
            sanitize_failure_reason("rejected: passkey=s3cr3t &uid=9")
        );
        assert_eq!(
            "sent <redacted> upstream",
            sanitize_failure_reason("sent TORRENT_PASS=s3cr3t upstream")
        );
        // A bare question mark in prose is not a URL and stays put.
        assert_eq!(
            "unregistered torrent? retry later",
            sanitize_failure_reason("unregistered torrent? retry later")
        );
    }

    #[test]
    fn a_stored_failure_reason_is_capped_and_single_line() {
        let long = "why ".repeat(FAILURE_REASON_MAX_CHARS);
        let stored = sanitize_failure_reason(&long);
        assert!(stored.chars().count() <= FAILURE_REASON_MAX_CHARS);
        assert!(stored.ends_with(" …"), "truncation is visible: {stored}");
        assert!(
            !stored.contains("wh …"),
            "the cut falls between tokens, never inside one: {stored}"
        );
        // A single token too long to keep whole is char-cut, because the fold
        // stores it verbatim and a shorter prefix of it is still verbatim.
        let one_token = "x".repeat(FAILURE_REASON_MAX_CHARS * 3);
        let stored = sanitize_failure_reason(&one_token);
        assert!(stored.chars().count() <= FAILURE_REASON_MAX_CHARS);
        assert!(stored.starts_with("xxx") && stored.ends_with(" …"));
        assert_eq!(
            "line one line two",
            sanitize_failure_reason("line one\nline two")
        );
    }

    #[test]
    fn the_fold_is_idempotent_for_every_input() {
        // The per-child failure dedup composes a value, folds it, and compares
        // it against a column the repo gate folded again. One input where
        // `fold(fold(x)) != fold(x)` makes that comparison permanently unequal
        // and a replayed retirement duplicates a history row per child forever.
        let url = "https://tracker.example/aaaaaaaa/announce?passkey=s3cr3t";
        let inputs = vec![
            String::new(),
            "   ".to_owned(),
            "plain prose".to_owned(),
            url.to_owned(),
            format!("dead: {url}"),
            "rejected: passkey=s3cr3t".to_owned(),
            "auth: https://user:pw@tracker.example/a/b".to_owned(),
            "x".repeat(FAILURE_REASON_MAX_CHARS * 2),
            "why ".repeat(FAILURE_REASON_MAX_CHARS),
        ];
        // The regression: a URL-shaped token that ENDS at the cut keeps the
        // marker glued to it, and the second fold re-reads the pair as a URL and
        // drops the marker with the path. The label prefix a retirement reason
        // carries is what shifts a real error's URL onto that offset, so the
        // whole neighbourhood is swept rather than one offset guessed.
        let swept = (440..500).map(|pad| format!("{} {url} tail", "y".repeat(pad)));
        for raw in inputs.into_iter().chain(swept) {
            let once = sanitize_failure_reason(&raw);
            assert_eq!(
                once,
                sanitize_failure_reason(&once),
                "fold is not idempotent for {raw:?} -> {once:?}"
            );
            assert!(
                !once.contains("s3cr3t") && !once.contains("pw@"),
                "no credential survives: {once}"
            );
        }
    }

    #[test]
    fn a_client_reported_error_is_sanitised_at_construction() {
        let wrapped = ClientReportedError::new("dead: http://t.example/announce?passkey=x");
        assert_eq!("dead: http://t.example/<redacted>", wrapped.as_str());
        assert_eq!(wrapped.as_str(), wrapped.to_string());
    }
}
