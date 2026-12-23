//! Parse a RuTracker `tracker.php` results page into typed [`Release`] rows
//! and normalise titles, ported from Jackett's bespoke `RuTracker.cs`.
//!
//! The optional move-tags-to-end and add-RUS behaviours
//! (both default-off in Jackett) are not ported.

use std::collections::BTreeSet;

use cider_core::{IndexerCategory, ReleaseProtocol};
use jiff::Timestamp;
use regex::Regex;
use tl::{Node, Parser};
use url::Url;

use crate::error::{ParseErrorKind, ParseFailure};
use crate::release::Release;
use crate::trackers::html;

// `tl` lacks a child combinator, so we select every `tr` and keep those carrying a download anchor — the standard `:has`-workaround for `tl`-parsed HTML trackers.
const SELECTOR_ROW: &str = "tr";
// The `.torrent` download anchor; its absence marks a non-result row.
const SELECTOR_DOWNLOAD: &str = "a.tr-dl";
const SELECTOR_TITLE: &str = "a.tLink";
const SELECTOR_SIZE: &str = "td.tor-size";
const SELECTOR_SEEDERS: &str = "b.seedmed";
const SELECTOR_LEECHERS: &str = "td.leechmed";
// `tl` 0.7 cannot match `?`/`=` inside an attribute-value selector, so the href is filtered in Rust.
const SELECTOR_ANCHOR: &str = "a";
const CATEGORY_HREF_PREFIX: &str = "tracker.php?f=";
const SELECTOR_TS_CELL: &str = "td[data-ts_text]";
// Class marking the size cell, used to tell it apart from the date cell (both expose `data-ts_text`).
const CLASS_SIZE_CELL: &str = "tor-size";
const ATTR_TS: &str = "data-ts_text";
// Substring marking a "seeder last seen N days ago" cell — counts as zero.
const SEEDERS_LAST_SEEN_MARKER: &str = "дн";
const FORUM_PREFIX: &str = "forum/";
const FORUM_ID_KEY: &str = "f";
const LOGGED_IN_ELEMENT_ID: &str = "logged-in-username";

/// Whether a response body is a logged-out / login-wall page: the
/// authenticated marker *element* (`id="logged-in-username"`) is absent.
/// This is a structural check, not a substring scan — a page that merely
/// mentions the marker text elsewhere (a comment, a result title, an
/// injected node) does not count as logged in. A body that does not parse
/// as HTML is treated as logged out (fail closed).
pub(super) fn is_logged_out(body: &str) -> bool {
    tl::parse(body, tl::ParserOptions::default()).map_or(true, |dom| {
        dom.get_element_by_id(LOGGED_IN_ELEMENT_ID).is_none()
    })
}

/// Parse a RuTracker results page into release rows. Rows missing a
/// mandatory field (download link, title, size, or date) are skipped; a
/// page with no result rows yields an empty vector. `base` is the tracker
/// base URL the relative row hrefs resolve against.
///
/// # Errors
/// Returns the detail with [`ParseErrorKind::MalformedXml`] when the body
/// cannot be parsed as HTML at all.
pub fn releases(
    body: &str,
    base: &Url,
    normalizer: &TitleNormalizer,
) -> Result<Vec<Release>, ParseFailure> {
    let dom = tl::parse(body, tl::ParserOptions::default()).map_err(|err| ParseFailure {
        detail: err.to_string(),
        kind: ParseErrorKind::MalformedXml,
    })?;
    let parser = dom.parser();
    let Some(rows) = dom.query_selector(SELECTOR_ROW) else {
        return Ok(Vec::new());
    };
    Ok(rows
        .filter_map(|handle| handle.get(parser))
        .filter_map(|node| row_release(parser, node, base, normalizer))
        .collect())
}

fn row_release(
    parser: &Parser<'_>,
    node: &Node<'_>,
    base: &Url,
    normalizer: &TitleNormalizer,
) -> Option<Release> {
    let row = node.as_tag()?;
    let download_href = first_attr(parser, row, SELECTOR_DOWNLOAD, "href")?;
    let download_url = base.join(&format!("{FORUM_PREFIX}{download_href}")).ok()?;
    let title_node = first_match(parser, row, SELECTOR_TITLE)?;
    let raw_title = html::text(title_node, parser).trim().to_owned();
    if raw_title.is_empty() {
        return None;
    }
    let size_bytes = first_attr(parser, row, SELECTOR_SIZE, ATTR_TS)
        .as_deref()
        .and_then(parse_u64)?;
    let published_at = row_date(parser, row)?;
    let categories = row_categories(parser, row);
    let title = normalizer.normalize(&raw_title, &categories);
    if title.is_empty() {
        return None;
    }
    Some(Release {
        title,
        download_url,
        protocol: ReleaseProtocol::Torrent,
        size_bytes,
        seeders: Some(row_seeders(parser, row)),
        leechers: row_leechers(parser, row),
        published_at,
        categories,
        source_signals: None,
        audio: None,
        imdb_id: None,
    })
}

fn row_date(parser: &Parser<'_>, row: &tl::HTMLTag<'_>) -> Option<Timestamp> {
    let epoch = row
        .query_selector(parser, SELECTOR_TS_CELL)
        .into_iter()
        .flatten()
        .filter_map(|handle| handle.get(parser))
        .filter_map(Node::as_tag)
        .filter(|cell| !class_contains(cell, CLASS_SIZE_CELL))
        .find_map(|cell| html::attribute(cell, ATTR_TS))
        .and_then(|raw| parse_i64(&raw))?;
    Timestamp::from_second(epoch).ok()
}

fn row_seeders(parser: &Parser<'_>, row: &tl::HTMLTag<'_>) -> u32 {
    first_text(parser, row, SELECTOR_SEEDERS).map_or(0, |text| {
        if text.contains(SEEDERS_LAST_SEEN_MARKER) {
            0
        } else {
            digits_u32(&text)
        }
    })
}

fn row_leechers(parser: &Parser<'_>, row: &tl::HTMLTag<'_>) -> Option<u32> {
    first_text(parser, row, SELECTOR_LEECHERS).map(|text| digits_u32(&text))
}

// An unmapped or absent forum id yields an empty set (the C# leaves such rows uncategorised rather than inventing a bucket).
fn row_categories(parser: &Parser<'_>, row: &tl::HTMLTag<'_>) -> BTreeSet<IndexerCategory> {
    let mut categories = BTreeSet::new();
    let category = row
        .query_selector(parser, SELECTOR_ANCHOR)
        .into_iter()
        .flatten()
        .filter_map(|handle| handle.get(parser))
        .filter_map(Node::as_tag)
        .filter_map(|anchor| html::attribute(anchor, "href"))
        .find(|href| href.starts_with(CATEGORY_HREF_PREFIX))
        .and_then(|href| query_arg(&href, FORUM_ID_KEY))
        .and_then(|id| id.parse::<u32>().ok())
        .and_then(forum_category);
    if let Some(category) = category {
        categories.insert(category);
    }
    categories
}

fn first_match<'dom>(
    parser: &'dom Parser<'dom>,
    row: &tl::HTMLTag<'dom>,
    selector: &str,
) -> Option<&'dom tl::HTMLTag<'dom>> {
    row.query_selector(parser, selector)
        .into_iter()
        .flatten()
        .filter_map(|handle| handle.get(parser))
        .find_map(Node::as_tag)
}

fn first_attr(
    parser: &Parser<'_>,
    row: &tl::HTMLTag<'_>,
    selector: &str,
    attribute: &str,
) -> Option<String> {
    first_match(parser, row, selector).and_then(|tag| html::attribute(tag, attribute))
}

fn first_text(parser: &Parser<'_>, row: &tl::HTMLTag<'_>, selector: &str) -> Option<String> {
    first_match(parser, row, selector).map(|tag| html::text(tag, parser).trim().to_owned())
}

fn class_contains(tag: &tl::HTMLTag<'_>, needle: &str) -> bool {
    html::attribute(tag, "class").is_some_and(|class| class.contains(needle))
}

fn query_arg(href: &str, key: &str) -> Option<String> {
    let query = href.split_once('?').map(|(_, rest)| rest)?;
    query.split('&').find_map(|pair| {
        pair.split_once('=')
            .filter(|(name, _)| *name == key)
            .map(|(_, value)| value.to_owned())
    })
}

fn parse_u64(raw: &str) -> Option<u64> {
    raw.trim().parse::<u64>().ok()
}

fn parse_i64(raw: &str) -> Option<i64> {
    raw.trim().parse::<i64>().ok()
}

// Collect the leading run of ASCII digits in `text` into a `u32`, ignoring any separators (RuTracker pads counts with thin spaces).
fn digits_u32(text: &str) -> u32 {
    text.chars()
        .filter(char::is_ascii_digit)
        .collect::<String>()
        .parse::<u32>()
        .unwrap_or(0)
}

// A representative subset of RuTracker's several-hundred-entry forum table, covering the major buckets cider routes on.
fn forum_category(forum_id: u32) -> Option<IndexerCategory> {
    const NEWZNAB_MOVIES: u16 = 2000;
    const NEWZNAB_TV: u16 = 5000;
    const NEWZNAB_TV_FOREIGN: u16 = 5020;
    const NEWZNAB_AUDIO: u16 = 3000;
    const NEWZNAB_BOOKS: u16 = 7000;
    const NEWZNAB_PC_GAMES: u16 = 4050;
    match forum_id {
        // Movies (generic / foreign)
        22 | 941 | 4 | 208 => Some(IndexerCategory::Other(NEWZNAB_MOVIES)),
        7 | 187 | 209 | 484 => Some(IndexerCategory::MoviesForeign),
        // Movies HD / UHD / Blu-ray
        2198 | 313 | 312 | 930 | 2343 => Some(IndexerCategory::MoviesHD),
        718 | 775 | 1457 | 1940 | 84 => Some(IndexerCategory::MoviesUHD),
        // TV (generic / foreign / HD / UHD)
        9 | 80 | 175 | 921 | 815 | 920 => Some(IndexerCategory::Other(NEWZNAB_TV)),
        189 | 235 | 242 | 911 | 915 | 717 => Some(IndexerCategory::Other(NEWZNAB_TV_FOREIGN)),
        // TV HD includes the animated-series HD/DVD forums (Мультсериалы
        // HD/DVD Video, `RuTracker.cs` 1460/816 → TVHD); 921/815 (the
        // Мультсериалы parent + SD Video) already fall under generic/foreign
        // TV above, so a TV search reaches animated series.
        81 | 1460 | 816 | 2366 | 266 | 193 => Some(IndexerCategory::TVHD),
        119 | 498 => Some(IndexerCategory::TVUHD),
        // Anime
        33 | 1106 | 1105 | 599 | 1389 | 1390 | 404 => Some(IndexerCategory::TVAnime),
        // Audio
        560 | 794 | 557 | 558 | 1131 | 1133 => Some(IndexerCategory::MusicLossless),
        436 | 1396 | 2309 | 1130 | 1132 => Some(IndexerCategory::MusicMP3),
        185 | 809 | 409 | 969 => Some(IndexerCategory::Other(NEWZNAB_AUDIO)),
        // Books
        21 | 2157 | 765 | 1101 | 745 | 1802 => Some(IndexerCategory::Other(NEWZNAB_BOOKS)),
        // Games
        5 | 635 | 127 | 647 | 52 | 51 => Some(IndexerCategory::Other(NEWZNAB_PC_GAMES)),
        _ => None,
    }
}

/// Compiled title-transform stack ported from Jackett `RuTracker.cs`'s
/// `TitleParser`. Compiled once and shared across a search's rows.
pub struct TitleNormalizer {
    dashes: Regex,
    double_four_k: Regex,
    tv_marker: Regex,
    tv_comma: Regex,
    tv_cyrillic_x: Regex,
    tv_season_episode_of: Regex,
    tv_season_episode: Regex,
    tv_season: Regex,
    tv_season_anime: Regex,
    tv_episode_of: Regex,
    tv_episode: Regex,
    tv_episode_anime_of: Regex,
    movie_director_block: Regex,
    movie_bluray_disc: Regex,
    strip_cyrillic: Regex,
    quality_tags: Vec<(Regex, &'static str)>,
    slash_open: Regex,
    slash_close: Regex,
    empty_brackets: Regex,
    whitespace: Regex,
}

impl TitleNormalizer {
    /// Compile the transform stack.
    ///
    /// # Errors
    /// Returns the [`regex::Error`] if any pattern fails to compile — these
    /// are fixed literals, so a failure is a build-time programmer error
    /// surfaced once at adapter construction rather than per row.
    pub fn create() -> Result<Self, regex::Error> {
        let quality_tags = [
            (r"(?i)\b-Rip\b", "Rip"),
            (r"(?i)\bHDTVRip\b", "HDTV"),
            (r"(?i)\bWEB-DLRip\b", "WEB-DL"),
            (r"(?i)\bWEBDLRip\b", "WEB-DL"),
            (r"(?i)\bWEBDL\b", "WEB-DL"),
        ]
        .into_iter()
        .map(|(pattern, replacement)| Regex::new(pattern).map(|regex| (regex, replacement)))
        .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            dashes: Regex::new(r"\p{Pd}")?,
            double_four_k: Regex::new(r"(?i)\b(2160p), 4K\b")?,
            // Presence probe for the season/episode word family, tested against
            // the RAW title to trigger the TV rewrite pass when the forum id is
            // not in `forum_category`'s map (categories empty → `is_tv` false).
            // Without it those season packs skip every TV rewrite and
            // `strip_cyrillic` then destroys the Cyrillic markers, leaking a
            // `/ : 1 / : 1-8 8` residue with no parseable SxxEyy. Covers the
            // plural/singular spellings the word alternations below accept.
            tv_marker: Regex::new(
                r"(?i)Сезон(?:ы|а)?|Сери(?:и|я|й)|Эпизод(?:ы|ов)?|Выпуск(?:и|ов)?",
            )?,
            tv_comma: Regex::new(r"\s(\d+),(\d+)")?,
            tv_cyrillic_x: Regex::new(r"(?i)([\s-])Х+([\s\)\]])")?,
            tv_season_episode_of: Regex::new(
                r"(?i)Сезон(?:ы|а)?\s*:*\s+(\d+).+(?:Сери(?:и|я|й)|Эпизод(?:ы|ов)?|Выпуск(?:и|ов)?)+\s*:*\s+(\d+(?:-\d+)?)\s*из\s*(\d+|\?)",
            )?,
            tv_season_episode: Regex::new(
                r"(?i)Сезон(?:ы|а)?\s*:*\s+(\d+).+(?:Сери(?:и|я|й)|Эпизод(?:ы|ов)?|Выпуск(?:и|ов)?)+\s*:*\s+(\d+(?:-\d+)?)",
            )?,
            tv_season: Regex::new(r"(?i)Сезон(?:ы|а)?\s*:*\s+(\d+(?:-\d+)?)")?,
            tv_season_anime: Regex::new(r"(?i)ТВ-*(?:(\d+))")?,
            tv_episode_of: Regex::new(
                r"(?i)(?:Сери(?:и|я|й)|Эпизод(?:ы|ов)?|Выпуск(?:и|ов)?)+\s*:*\s+(\d+(?:-\d+)?)\s*из\s*(\d+|\?)",
            )?,
            tv_episode: Regex::new(
                r"(?i)(?:Сери(?:и|я|й)|Эпизод(?:ы|ов)?|Выпуск(?:и|ов)?)+\s*:*\s+(\d+(?:-\d+)?)",
            )?,
            tv_episode_anime_of: Regex::new(r"\[(\d+(\+\d+)?)\s+из\s+(\d+(\+\d+)?)\]")?,
            movie_director_block: Regex::new(r"(?i)(\([\p{Cyrillic}\W]+)(?:\s/\s(.+?))?\)")?,
            movie_bluray_disc: Regex::new(r"(?i)\bBlu-ray Disc\b")?,
            strip_cyrillic: Regex::new(
                r"(?i)(\([\p{Cyrillic}\W]+\))|(^[\p{Cyrillic}\W\d]+/ )|([\p{Cyrillic} \-]+,+)|([\p{Cyrillic}]+)",
            )?,
            quality_tags,
            slash_open: Regex::new(r"\(\s*/\s*")?,
            slash_close: Regex::new(r"\s*/\s*\)")?,
            empty_brackets: Regex::new(r"[\[\(]\s*[\)\]]")?,
            whitespace: Regex::new(r"\s+")?,
        })
    }

    /// Normalise a raw RuTracker title given its release categories. TV
    /// rows get the Cyrillic season/episode → `SxxEyy` rewrites; movie rows
    /// get the director-block and Blu-ray-Disc fixes; the Russian half of a
    /// bilingual title is then stripped (RuTracker's default behaviour).
    ///
    /// The TV rewrite pass runs when the category maps to a TV bucket (the
    /// primary path) OR when the raw title carries a season/episode marker
    /// word.
    #[must_use]
    pub fn normalize(&self, title: &str, categories: &BTreeSet<IndexerCategory>) -> String {
        const TRIM_CHARS: &[char] = &[
            ' ', '&', ',', '.', '!', '?', '+', '-', '_', '|', '/', '\\', ':',
        ];
        let mut out = self.dashes.replace_all(title, "-").into_owned();
        out = self.double_four_k.replace_all(&out, "${1}").into_owned();
        if is_tv(categories) || self.tv_marker.is_match(title) {
            out = self.tv_comma.replace_all(&out, " ${1}-${2}").into_owned();
            out = self
                .tv_cyrillic_x
                .replace_all(&out, "${1}XX${2}")
                .into_owned();
            out = self
                .tv_season_episode_of
                .replace_all(&out, "S${1}E${2} of ${3}")
                .into_owned();
            out = self
                .tv_season_episode
                .replace_all(&out, "S${1}E${2}")
                .into_owned();
            out = self.tv_season.replace_all(&out, "S${1}").into_owned();
            out = self.tv_season_anime.replace_all(&out, "S${1}").into_owned();
            out = self
                .tv_episode_of
                .replace_all(&out, "E${1} of ${2}")
                .into_owned();
            out = self.tv_episode.replace_all(&out, "E${1}").into_owned();
            out = self
                .tv_episode_anime_of
                .replace_all(&out, "[E${1} of ${3}]")
                .into_owned();
        } else if is_movie(categories) {
            out = self.movie_director_block.replace_all(&out, "").into_owned();
            out = self
                .movie_bluray_disc
                .replace_all(&out, "BR-DISK")
                .into_owned();
        }
        out = self
            .strip_cyrillic
            .replace_all(&out, "")
            .trim_matches(|c| c == ' ' || c == '-')
            .to_owned();
        for (pattern, replacement) in &self.quality_tags {
            out = pattern.replace_all(&out, *replacement).into_owned();
        }
        out = self.slash_open.replace_all(&out, "(").into_owned();
        out = self.slash_close.replace_all(&out, ")").into_owned();
        out = self.empty_brackets.replace_all(&out, "").into_owned();
        let trimmed = out.trim_matches(TRIM_CHARS).to_owned();
        self.whitespace.replace_all(&trimmed, " ").trim().to_owned()
    }
}

fn is_tv(categories: &BTreeSet<IndexerCategory>) -> bool {
    categories
        .iter()
        .any(|category| (5000..6000).contains(&category.newznab_code()))
}

fn is_movie(categories: &BTreeSet<IndexerCategory>) -> bool {
    categories
        .iter()
        .any(|category| (2000..3000).contains(&category.newznab_code()))
}

#[cfg(test)]
mod test;
