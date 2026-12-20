//! Release-group extractor.
//!
//! Operates on the tokenised form (post-normalise) so dot- and underscore-
//! separated release names produce the same answer as space-separated ones.

const DASH: char = '-';
const UNDERSCORE: char = '_';
const PAREN_OPEN: char = '(';
const PAREN_CLOSE: char = ')';
const BRACKET_OPEN: char = '[';
const BRACKET_CLOSE: char = ']';

const MIN_GROUP_LEN: usize = 2;
const MAX_GROUP_LEN: usize = 32;

/// Trailing release-group identifier (without the leading dash).
#[must_use]
pub fn extract(tokens: &[String]) -> Option<String> {
    if tokens.is_empty() {
        return None;
    }
    let last = tokens.last()?.as_str();
    if let Some(g) = pick_bracket_suffix(last) {
        return Some(g);
    }
    pick_dash_suffix(last)
}

fn pick_bracket_suffix(token: &str) -> Option<String> {
    let trimmed = token.trim_end();
    let (open, close) = if trimmed.ends_with(BRACKET_CLOSE) {
        (BRACKET_OPEN, BRACKET_CLOSE)
    } else if trimmed.ends_with(PAREN_CLOSE) {
        (PAREN_OPEN, PAREN_CLOSE)
    } else {
        return None;
    };
    let close_idx = trimmed.len() - close.len_utf8();
    let open_idx = trimmed[..close_idx].rfind(open)?;
    let inner = trimmed[open_idx + open.len_utf8()..close_idx].trim();
    accept_group(inner)
}

fn pick_dash_suffix(token: &str) -> Option<String> {
    let trimmed = token.trim_end();
    let dash_idx = trimmed.rfind(DASH)?;
    let candidate = trimmed[dash_idx + DASH.len_utf8()..].trim();
    accept_group(candidate)
}

fn accept_group(candidate: &str) -> Option<String> {
    let candidate = candidate.trim_matches(|c: char| c.is_whitespace() || c == DASH);
    if candidate.len() < MIN_GROUP_LEN || candidate.len() > MAX_GROUP_LEN {
        return None;
    }
    if !candidate
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == DASH || c == UNDERSCORE)
    {
        return None;
    }
    if candidate.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some(candidate.to_owned())
}

#[cfg(test)]
mod test {
    use super::extract;

    fn toks(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn empty_input_returns_none() {
        assert_eq!(None, extract(&toks(&[])));
    }

    #[test]
    fn trailing_dash_group_recognised() {
        // post-normalise tokens of "The.Rookie.S07E08.Wildfire.720p.AMZN.WEB-DL.DDP5.1.H.264-NTb"
        assert_eq!(
            Some("NTb".to_owned()),
            extract(&toks(&[
                "The", "Rookie", "S07E08", "Wildfire", "720p", "AMZN", "WEB-DL", "DDP5", "1", "H",
                "264-NTb",
            ])),
        );
    }

    #[test]
    fn bracketed_group_at_end_recognised() {
        assert_eq!(
            Some("FLUX".to_owned()),
            extract(&toks(&["Show", "S01E01", "1080p", "WEB-DL", "[FLUX]"])),
        );
    }

    #[test]
    fn parenthesised_group_at_end_recognised() {
        assert_eq!(Some("LEAK".to_owned()), extract(&toks(&["Show", "(LEAK)"])),);
    }

    #[test]
    fn dash_group_with_dashed_name_recognised() {
        // "[Erai-raws]" at the end → bracket-suffix picks "Erai-raws"
        assert_eq!(
            Some("Erai-raws".to_owned()),
            extract(&toks(&["Show", "2024", "1080p", "[Erai-raws]"])),
        );
    }

    #[test]
    fn no_dash_in_final_token_returns_none() {
        assert_eq!(None, extract(&toks(&["Just", "a", "title"])));
    }

    #[test]
    fn rejects_all_digit_candidate() {
        assert_eq!(None, extract(&toks(&["Title-1234"])));
    }

    #[test]
    fn rejects_too_short_candidate() {
        assert_eq!(None, extract(&toks(&["Title-X"])));
    }

    #[test]
    fn rejects_too_long_candidate() {
        let long = "x".repeat(50);
        let token = format!("Title-{long}");
        assert_eq!(None, extract(&[token]));
    }

    #[test]
    fn web_dl_internal_dash_does_not_match_when_last_token_has_no_dash() {
        // WEB-DL is in a middle token; final token "DUB" has no dash → None.
        assert_eq!(
            None,
            extract(&toks(&["Title", "2024", "4K", "HDR", "WEB-DL", "DUB"])),
        );
    }
}
