//! Minimal `*`-wildcard glob matcher for per-subscriber event-type filters.
//!
//! A subscriber declares the event types it wants as patterns such as
//! `cider.media.*` or `cider.indexer.failed.v1`; only `*` is special, and it
//! matches any run of zero or more characters (including dots). Every other
//! byte is matched literally. This is deliberately not a full glob (`?`, `[…]`,
//! escapes) — pulling a glob crate for one wildcard is dependency cost we
//! decline.
//!
//! Matching is byte-wise. Event type strings are ASCII (`cider.<domain>.<…>`),
//! so a byte-level wildcard scan and a `char`-level one are equivalent here.

/// Return whether `candidate` matches `pattern`, where `*` in the pattern is
/// the only wildcard and matches any (possibly empty) run of bytes.
///
/// A pattern of a single `*` matches everything; a pattern with no `*` is an
/// exact-equality test.
#[must_use]
pub fn matches(pattern: &str, candidate: &str) -> bool {
    matches_bytes(pattern.as_bytes(), candidate.as_bytes())
}

// Two-pointer scan with backtracking on the most recent `*`.
fn matches_bytes(pattern: &[u8], candidate: &[u8]) -> bool {
    const STAR: u8 = b'*';

    let mut p = 0_usize;
    let mut c = 0_usize;
    let mut star: Option<usize> = None;
    let mut mark = 0_usize;

    while c < candidate.len() {
        if p < pattern.len() && pattern[p] == STAR {
            star = Some(p);
            mark = c;
            p += 1;
        } else if p < pattern.len() && pattern[p] == candidate[c] {
            p += 1;
            c += 1;
        } else if let Some(star_pos) = star {
            p = star_pos + 1;
            mark += 1;
            c = mark;
        } else {
            return false;
        }
    }

    while p < pattern.len() && pattern[p] == STAR {
        p += 1;
    }
    p == pattern.len()
}

#[cfg(test)]
mod test {
    use super::matches;

    #[test]
    fn exact_match_with_no_wildcard() {
        assert!(matches(
            "cider.media.imported.v1",
            "cider.media.imported.v1"
        ));
        assert!(!matches(
            "cider.media.imported.v1",
            "cider.media.grabbed.v1"
        ));
    }

    #[test]
    fn trailing_star_matches_prefix_family() {
        assert!(matches("cider.media.*", "cider.media.imported.v1"));
        assert!(matches("cider.media.*", "cider.media.grabbed.v1"));
        assert!(!matches("cider.media.*", "cider.indexer.failed.v1"));
    }

    #[test]
    fn star_matches_across_dots() {
        assert!(matches("cider.*.v1", "cider.media.imported.v1"));
        assert!(matches("cider.*", "cider.indexer.failed.v1"));
    }

    #[test]
    fn bare_star_matches_everything() {
        assert!(matches("*", "cider.media.imported.v1"));
        assert!(matches("*", ""));
    }

    #[test]
    fn trailing_star_matches_empty_remainder() {
        assert!(matches(
            "cider.media.imported.v1*",
            "cider.media.imported.v1"
        ));
    }

    #[test]
    fn leading_star_matches_suffix() {
        assert!(matches("*.v1", "cider.media.imported.v1"));
        assert!(!matches("*.v2", "cider.media.imported.v1"));
    }

    #[test]
    fn interior_star_requires_both_anchors() {
        assert!(matches("cider.*.imported.v1", "cider.media.imported.v1"));
        assert!(!matches("cider.*.imported.v1", "cider.media.grabbed.v1"));
    }

    #[test]
    fn consecutive_stars_collapse() {
        assert!(matches("cider.**.v1", "cider.media.imported.v1"));
    }

    #[test]
    fn literal_longer_than_candidate_does_not_match() {
        assert!(!matches("cider.media.imported.v1", "cider.media"));
    }

    #[test]
    fn empty_pattern_matches_only_empty_candidate() {
        assert!(matches("", ""));
        assert!(!matches("", "x"));
    }
}
