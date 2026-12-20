//! Resolution extractor.

use cider_core::Resolution;

const TOKEN_480P: &str = "480p";
const TOKEN_576P: &str = "576p";
const TOKEN_720P: &str = "720p";
const TOKEN_1080P: &str = "1080p";
const TOKEN_2160P: &str = "2160p";
const TOKEN_4K: &str = "4k";
const TOKEN_UHD: &str = "uhd";

/// Match the first resolution-style token in the input.
///
/// `4K` and `UHD` are aliased to `R2160p`. Scan is case-insensitive.
#[must_use]
pub fn extract(tokens: &[String]) -> Option<Resolution> {
    tokens.iter().find_map(|t| match_token(t))
}

pub fn match_token(token: &str) -> Option<Resolution> {
    let token = crate::normalise::trim_bracket_edges(token);
    if eq_ci(token, TOKEN_480P) {
        Some(Resolution::R480p)
    } else if eq_ci(token, TOKEN_576P) {
        Some(Resolution::R576p)
    } else if eq_ci(token, TOKEN_720P) {
        Some(Resolution::R720p)
    } else if eq_ci(token, TOKEN_1080P) {
        Some(Resolution::R1080p)
    } else if eq_ci(token, TOKEN_2160P) || eq_ci(token, TOKEN_4K) || eq_ci(token, TOKEN_UHD) {
        Some(Resolution::R2160p)
    } else {
        None
    }
}

fn eq_ci(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

#[cfg(test)]
mod test {
    use super::extract;
    use cider_core::Resolution;

    fn toks(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn returns_none_on_empty() {
        assert_eq!(None, extract(&toks(&[])));
    }

    #[test]
    fn matches_canonical_p_tokens() {
        assert_eq!(Some(Resolution::R480p), extract(&toks(&["foo", "480p"])));
        assert_eq!(Some(Resolution::R576p), extract(&toks(&["foo", "576p"])));
        assert_eq!(Some(Resolution::R720p), extract(&toks(&["foo", "720p"])));
        assert_eq!(Some(Resolution::R1080p), extract(&toks(&["foo", "1080p"])));
        assert_eq!(Some(Resolution::R2160p), extract(&toks(&["foo", "2160p"])));
    }

    #[test]
    fn aliases_4k_and_uhd_to_2160p() {
        assert_eq!(Some(Resolution::R2160p), extract(&toks(&["4K"])));
        assert_eq!(Some(Resolution::R2160p), extract(&toks(&["UHD"])));
        assert_eq!(Some(Resolution::R2160p), extract(&toks(&["uhd"])));
    }

    #[test]
    fn case_insensitive() {
        assert_eq!(Some(Resolution::R1080p), extract(&toks(&["1080P"])));
    }

    #[test]
    fn returns_first_match_only() {
        assert_eq!(Some(Resolution::R720p), extract(&toks(&["720p", "1080p"])),);
    }

    #[test]
    fn ignores_unrelated_tokens() {
        assert_eq!(None, extract(&toks(&["BluRay", "x264"])));
    }
}
