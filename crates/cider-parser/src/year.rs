//! Year extractor.
//!
//! A year is a 4-digit token whose numeric value falls in
//! [`MIN_YEAR`, `MAX_YEAR`]. Resolution tokens like `1080p` and
//! `2160p` are not 4-digit-pure (they carry a trailing `p`) so they
//! cannot collide. Bracketed years like `(2024)` are recognised by
//! stripping a leading `(` and trailing `)` from the token.
//!
//! Strategy: scan tokens; the first matching token wins. Films of the
//! same name re-released in a different year are exceedingly rare and
//! when they do happen the canonical title-year is also the first one.

const MIN_YEAR: u16 = 1900;
const MAX_YEAR: u16 = 2100;
const YEAR_TOKEN_LEN: usize = 4;
const PAREN_OPEN: char = '(';
const PAREN_CLOSE: char = ')';
const BRACKET_OPEN: char = '[';
const BRACKET_CLOSE: char = ']';

/// First 4-digit token in `[MIN_YEAR, MAX_YEAR]`, paren- and
/// bracket-tolerant.
#[must_use]
pub fn extract(tokens: &[String]) -> Option<u16> {
    tokens.iter().find_map(|t| try_parse_year(t))
}

/// A year wrapped in the plex library-folder brackets — `(2019)`, `[2019]` — or
/// `None` when the token is not bracketed or not a valid year. Distinct from
/// [`extract`]'s first-bare-token rule: a library folder pins its canonical year
/// in brackets, so a leading numeric title word (`2001 A Space Odyssey (1968)`)
/// is not mistaken for the year.
pub fn from_bracketed_token(token: &str) -> Option<u16> {
    if token.starts_with(['(', '[']) {
        try_parse_year(token)
    } else {
        None
    }
}

fn try_parse_year(token: &str) -> Option<u16> {
    let cleaned = strip_outer_punct(token);
    let candidate = leading_year(cleaned)?;
    let parsed: u16 = candidate.parse().ok()?;
    if (MIN_YEAR..=MAX_YEAR).contains(&parsed) {
        Some(parsed)
    } else {
        None
    }
}

// Range packs are catalogued under their first year, matching the first-match-wins rule for a single year.
fn leading_year(cleaned: &str) -> Option<&str> {
    if cleaned.len() == YEAR_TOKEN_LEN {
        return Some(cleaned);
    }
    let bytes = cleaned.as_bytes();
    if bytes.len() > YEAR_TOKEN_LEN
        && bytes[YEAR_TOKEN_LEN] == b'-'
        && bytes[..YEAR_TOKEN_LEN].iter().all(u8::is_ascii_digit)
    {
        return cleaned.get(..YEAR_TOKEN_LEN);
    }
    None
}

fn strip_outer_punct(token: &str) -> &str {
    // Trailing comma included: the RuTracker convention opens its metadata
    // group with the year, so the token arrives as `[2024,`.
    token.trim_matches(|c| {
        matches!(
            c,
            PAREN_OPEN | BRACKET_OPEN | PAREN_CLOSE | BRACKET_CLOSE | ','
        )
    })
}

#[cfg(test)]
mod test {
    use super::extract;

    fn toks(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn returns_none_when_no_year_present() {
        assert_eq!(None, extract(&toks(&["The", "Rookie", "S07E08"])));
    }

    #[test]
    fn first_in_range_4_digit_token_wins() {
        assert_eq!(Some(2024), extract(&toks(&["Title", "2024", "1080p"])));
    }

    #[test]
    fn parenthesised_year_recognised() {
        assert_eq!(Some(2018), extract(&toks(&["War", "Dogs", "(2018)"])));
    }

    #[test]
    fn bracketed_year_recognised() {
        assert_eq!(Some(2025), extract(&toks(&["Album", "[2025]"])));
    }

    #[test]
    fn rejects_out_of_range_4_digits() {
        assert_eq!(None, extract(&toks(&["weird", "9999"])));
        assert_eq!(None, extract(&toks(&["weird", "1800"])));
    }

    #[test]
    fn ignores_non_4_digit_tokens() {
        assert_eq!(None, extract(&toks(&["S03E07", "101", "12345"])));
    }

    #[test]
    fn resolution_tokens_do_not_collide() {
        assert_eq!(None, extract(&toks(&["1080p", "2160p", "720p"])));
    }

    #[test]
    fn first_match_wins_when_multiple() {
        assert_eq!(
            Some(1999),
            extract(&toks(&["Matrix", "1999", "RM", "2007"])),
        );
    }

    #[test]
    fn bracketed_year_range_takes_first() {
        assert_eq!(Some(1991), extract(&toks(&["Duck", "[1991-1992,"])));
    }

    #[test]
    fn parenthesised_year_range_takes_first() {
        assert_eq!(Some(1992), extract(&toks(&["Zugan", "(1992-1993)"])));
    }

    #[test]
    fn bare_year_range_takes_first() {
        assert_eq!(Some(1988), extract(&toks(&["Henry", "1988-1992"])));
    }

    #[test]
    fn rejects_range_with_out_of_range_first_year() {
        assert_eq!(None, extract(&toks(&["weird", "1234-5678"])));
    }

    #[test]
    fn bracket_glued_year_is_not_extracted() {
        // "[TV][13 13][2008, DVDRip]" tokenises with a glued "13][2008," token;
        // the year sits mid-token, not at the leading edge, so it is left
        // unparsed (a documented limitation, not a range).
        assert_eq!(None, extract(&toks(&["13][2008,"])));
    }
}
