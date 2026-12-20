//! Provider-boundary hardening helpers shared by the metadata adapters.
//!
//! A metadata provider is an untrusted upstream: a compromised or garbage
//! response must not store a non-https artwork URL that the app later serves
//! into an `<img src>`, nor unbounded free text (title, overview) or an
//! unbounded genre array that floods the DB and every DTO.

use url::Url;

/// Generous upper bound on a stored provider title, in `char`s. Well above any
/// real movie or series title, so genuine data is never affected; a longer
/// value is a garbage/hostile response and is clamped at the boundary.
pub const MAX_TITLE_LEN: usize = 1024;

/// Generous upper bound on a stored provider overview/synopsis, in `char`s. A
/// real overview is a few hundred chars; this is far above that, so genuine
/// data is untouched while a pathological body is bounded at the boundary.
pub const MAX_OVERVIEW_LEN: usize = 8192;

/// Upper bound on the number of genres carried from a provider response. Far
/// above any real genre count; bounds only a pathological array.
pub const MAX_GENRES: usize = 50;

const SCHEME_HTTPS: &str = "https";

/// Accept an artwork [`Url`] only when it is `https`, returning `None` for any
/// other scheme. A non-https URL from a provider response is rejected at the
/// boundary so it can never reach an `<img src>`.
pub fn https_only(url: Url) -> Option<Url> {
    (url.scheme() == SCHEME_HTTPS).then_some(url)
}

/// Clamp a provider-supplied title to [`MAX_TITLE_LEN`] `char`s, truncating on
/// a `char` boundary so a multibyte codepoint is never split. A title within
/// the bound is returned unchanged.
pub fn clamp_title(title: String) -> String {
    clamp_chars(title, MAX_TITLE_LEN)
}

/// Clamp a provider-supplied overview to [`MAX_OVERVIEW_LEN`] `char`s, on a
/// `char` boundary. An overview within the bound is returned unchanged.
pub fn clamp_overview(overview: String) -> String {
    clamp_chars(overview, MAX_OVERVIEW_LEN)
}

/// Truncate `genres` to at most [`MAX_GENRES`] entries, dropping the overflow.
pub fn cap_genres(mut genres: Vec<String>) -> Vec<String> {
    genres.truncate(MAX_GENRES);
    genres
}

fn clamp_chars(text: String, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((boundary, _)) => text[..boundary].to_owned(),
        None => text,
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use url::Url;

    use super::{
        MAX_GENRES, MAX_OVERVIEW_LEN, MAX_TITLE_LEN, cap_genres, clamp_overview, clamp_title,
        https_only,
    };

    #[test]
    fn https_only_accepts_https() {
        let url = Url::parse("https://image.tmdb.org/t/p/original/poster.jpg").expect("url");
        assert_eq!(Some(url.clone()), https_only(url));
    }

    #[test]
    fn https_only_rejects_http() {
        let url = Url::parse("http://evil.example.com/x.jpg").expect("url");
        assert_eq!(None, https_only(url));
    }

    #[test]
    fn https_only_rejects_other_schemes() {
        let url = Url::parse("file:///etc/passwd").expect("url");
        assert_eq!(None, https_only(url));
    }

    #[test]
    fn clamp_title_leaves_short_title_unchanged() {
        let title = "Breaking Bad".to_owned();
        assert_eq!("Breaking Bad", clamp_title(title));
    }

    #[test]
    fn clamp_title_truncates_overlong_title_on_char_boundary() {
        let overlong = "é".repeat(MAX_TITLE_LEN + 100);
        let clamped = clamp_title(overlong);
        assert!(clamped.chars().count() <= MAX_TITLE_LEN);
        assert!(!clamped.is_empty());
        assert!(clamped.chars().all(|character| character == 'é'));
    }

    #[test]
    fn clamp_title_keeps_exactly_max_len() {
        let exact = "a".repeat(MAX_TITLE_LEN);
        assert_eq!(MAX_TITLE_LEN, clamp_title(exact).chars().count());
    }

    #[test]
    fn clamp_overview_leaves_short_overview_unchanged() {
        let overview = "An insomniac office worker...".to_owned();
        assert_eq!("An insomniac office worker...", clamp_overview(overview));
    }

    #[test]
    fn clamp_overview_truncates_overlong_overview_on_char_boundary() {
        let overlong = "é".repeat(MAX_OVERVIEW_LEN + 100);
        let clamped = clamp_overview(overlong);
        assert!(clamped.chars().count() <= MAX_OVERVIEW_LEN);
        assert!(!clamped.is_empty());
        assert!(clamped.chars().all(|character| character == 'é'));
    }

    #[test]
    fn clamp_overview_keeps_exactly_max_len() {
        let exact = "a".repeat(MAX_OVERVIEW_LEN);
        assert_eq!(MAX_OVERVIEW_LEN, clamp_overview(exact).chars().count());
    }

    #[test]
    fn cap_genres_truncates_oversized_list() {
        let oversized: Vec<String> = (0..MAX_GENRES + 25)
            .map(|index| format!("genre-{index}"))
            .collect();
        let capped = cap_genres(oversized);
        assert_eq!(MAX_GENRES, capped.len());
        assert_eq!("genre-0", capped[0]);
    }

    #[test]
    fn cap_genres_leaves_small_list_unchanged() {
        let small = vec!["Drama".to_owned(), "Crime".to_owned()];
        assert_eq!(
            vec!["Drama".to_owned(), "Crime".to_owned()],
            cap_genres(small)
        );
    }
}
