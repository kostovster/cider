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
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::collections::BTreeSet;

    use cider_core::{IndexerCategory, ReleaseProtocol};
    use url::Url;

    use super::{TitleNormalizer, digits_u32, forum_category, is_logged_out, query_arg, releases};

    fn base() -> Url {
        Url::parse("https://rutracker.org/").expect("base url")
    }

    fn normalizer() -> TitleNormalizer {
        TitleNormalizer::create().expect("patterns compile")
    }

    fn tv_categories() -> BTreeSet<IndexerCategory> {
        let mut set = BTreeSet::new();
        set.insert(IndexerCategory::TVHD);
        set
    }

    const ONE_ROW: &str = r#"<html><body><table id="tor-tbl"><tbody>
      <tr class="tCenter hl-tr">
        <td class="row1 f-name-col"><div class="f-name"><a href="tracker.php?f=2198">Зарубежное кино (HD)</a></div></td>
        <td class="row1 t-title-col"><div class="t-title"><a class="tLink" href="viewtopic.php?t=6543210">Дюна: Часть вторая / Dune: Part Two (2024) BDRemux 2160p</a></div></td>
        <td class="row1 tor-size" data-ts_text="64424509440"><a class="tr-dl" href="dl.php?t=6543210">60 GB</a></td>
        <td class="row1"><b class="seedmed">123</b></td>
        <td class="row1 leechmed">7</td>
        <td class="row1 small" data-ts_text="1709200000">29-Фев-24</td>
      </tr>
      <tr class="tCenter hl-tr">
        <td class="row1 f-name-col"><div class="f-name"><a href="tracker.php?f=189">Зарубежные сериалы</a></div></td>
        <td class="row1 t-title-col"><div class="t-title"><a class="tLink" href="viewtopic.php?t=6543211">Очень странные дела / Stranger Things Сезон: 4 Серии: 1-9 из 9 (2022) WEB-DLRip</a></div></td>
        <td class="row1 tor-size" data-ts_text="10737418240"><a class="tr-dl" href="dl.php?t=6543211">10 GB</a></td>
        <td class="row1"><b class="seedmed">last seen 5 дн</b></td>
        <td class="row1 leechmed">0</td>
        <td class="row1 small" data-ts_text="1660000000">09-Авг-22</td>
      </tr>
      <tr class="tCenter"><td>no download link here</td></tr>
    </tbody></table></body></html>"#;

    #[test]
    fn parses_two_rows_skipping_the_moderation_row() {
        let parsed = releases(ONE_ROW, &base(), &normalizer()).expect("valid html");
        assert_eq!(2, parsed.len());
    }

    #[test]
    fn movie_row_strips_russian_and_resolves_fields() {
        let parsed = releases(ONE_ROW, &base(), &normalizer()).expect("valid html");
        let movie = &parsed[0];
        assert_eq!("Dune: Part Two (2024) BDRemux 2160p", movie.title);
        assert_eq!(64_424_509_440, movie.size_bytes);
        assert_eq!(Some(123), movie.seeders);
        assert_eq!(Some(7), movie.leechers);
        assert_eq!(
            "https://rutracker.org/forum/dl.php?t=6543210",
            movie.download_url.as_str()
        );
        assert!(movie.categories.contains(&IndexerCategory::MoviesHD));
        assert_eq!(1_709_200_000, movie.published_at.as_second());
        assert_eq!(
            ReleaseProtocol::Torrent,
            movie.protocol,
            "a RuTracker release is a torrent"
        );
    }

    const ENTITY_ROWS: &str = r#"<html><body><table id="tor-tbl"><tbody>
      <tr class="tCenter hl-tr">
        <td class="row1 f-name-col"><div class="f-name"><a href="tracker.php?f=2198">Зарубежное кино (HD)</a></div></td>
        <td class="row1 t-title-col"><div class="t-title"><a class="tLink" href="viewtopic.php?t=6543212">Дэдпул и Росомаха / Deadpool &amp; Wolverine (2024) WEB-DL 1080p</a></div></td>
        <td class="row1 tor-size" data-ts_text="8589934592"><a class="tr-dl" href="dl.php?t=6543212">8 GB</a></td>
        <td class="row1"><b class="seedmed">321</b></td>
        <td class="row1 leechmed">12</td>
        <td class="row1 small" data-ts_text="1722000000">26-Июл-24</td>
      </tr>
      <tr class="tCenter hl-tr">
        <td class="row1 f-name-col"><div class="f-name"><a href="tracker.php?f=2198">Зарубежное кино (HD)</a></div></td>
        <td class="row1 t-title-col"><div class="t-title"><a class="tLink" href="viewtopic.php?t=6543213">Амели / Le Fabuleux Destin d&#039;Am&#233;lie Poulain (2001) BDRip 1080p</a></div></td>
        <td class="row1 tor-size" data-ts_text="4294967296"><a class="tr-dl" href="dl.php?t=6543213">4 GB</a></td>
        <td class="row1"><b class="seedmed">45</b></td>
        <td class="row1 leechmed">3</td>
        <td class="row1 small" data-ts_text="1600000000">13-Сен-20</td>
      </tr>
    </tbody></table></body></html>"#;

    #[test]
    fn titles_are_read_with_their_character_references_resolved() {
        let parsed = releases(ENTITY_ROWS, &base(), &normalizer()).expect("valid html");
        let titles: Vec<&str> = parsed
            .iter()
            .map(|release| release.title.as_str())
            .collect();
        assert_eq!(
            vec![
                "Deadpool & Wolverine (2024) WEB-DL 1080p",
                "Le Fabuleux Destin d'Amélie Poulain (2001) BDRip 1080p",
            ],
            titles
        );
    }

    #[test]
    fn tv_row_normalises_season_episode_and_zeroes_stale_seeders() {
        let parsed = releases(ONE_ROW, &base(), &normalizer()).expect("valid html");
        let tv = &parsed[1];
        assert!(
            tv.title.contains("S4E1-9 of 9"),
            "season/episode not normalised: {}",
            tv.title
        );
        assert!(tv.title.contains("Stranger Things"));
        assert_eq!(Some(0), tv.seeders);
    }

    #[test]
    fn page_without_table_is_empty() {
        let parsed = releases(
            "<html><body><p>nothing here</p></body></html>",
            &base(),
            &normalizer(),
        )
        .expect("valid html");
        assert!(parsed.is_empty());
    }

    #[test]
    fn normalizer_collapses_double_four_k_outside_tv() {
        let normalized = normalizer().normalize("Movie 2160p, 4K BDRemux", &BTreeSet::new());
        assert_eq!("Movie 2160p BDRemux", normalized);
    }

    #[test]
    fn normalizer_rewrites_webdlrip_quality_tag() {
        let normalized = normalizer().normalize("Show 2022 WEBDLRip", &tv_categories());
        assert!(normalized.contains("WEB-DL"), "got: {normalized}");
    }

    #[test]
    fn forum_id_map_covers_major_buckets_and_skips_unknown() {
        assert_eq!(Some(IndexerCategory::MoviesHD), forum_category(2198));
        assert_eq!(Some(IndexerCategory::TVAnime), forum_category(33));
        assert_eq!(Some(IndexerCategory::MusicLossless), forum_category(560));
        assert_eq!(None, forum_category(999_999));
    }

    #[test]
    fn forum_id_map_covers_animated_series_forums() {
        // Мультсериалы HD/DVD/UHD/SD Video + parent (RuTracker.cs 1460/816/
        // 498/815/921) all route to TV buckets so a TV search reaches
        // animated series.
        assert_eq!(Some(IndexerCategory::TVHD), forum_category(1460));
        assert_eq!(Some(IndexerCategory::TVHD), forum_category(816));
        assert_eq!(Some(IndexerCategory::TVUHD), forum_category(498));
        for forum_id in [815, 921] {
            assert!(
                forum_category(forum_id)
                    .is_some_and(|category| (5000..6000).contains(&category.newznab_code())),
                "forum {forum_id} must route to a TV bucket"
            );
        }
    }

    // The operator's real S1 animated-series title: Cyrillic-first, apostrophe-year, `Сезон … Серии … из …` season pack.
    const XMEN_S1: &str = "Люди Икс '97 / X-Men '97 / Сезон: 1 / Серии: 1-10 из 10 (Джейк Кастерена) [2024, США, мультсериал, WEB-DL 1080p] MVO + Original + Sub (Rus, Eng)";
    // The operator's real S2 partial-pack title.
    const XMEN_S2: &str = "Люди Икс '97 / X-Men '97 / Сезон: 2 / Серии: 1-2 из 9 [2026, США, мультсериал, WEB-DL 1080p] MVO + Original";

    #[test]
    fn animated_season_pack_normalises_to_parseable_range() {
        let normalized = normalizer().normalize(XMEN_S1, &tv_categories());
        // The English title with its apostrophe-year survives Russian-strip.
        assert!(
            normalized.contains("X-Men '97"),
            "apostrophe-year title lost: {normalized}"
        );
        // The Cyrillic season pack becomes the bare `S1E1-10 of 10` shape,
        // which cider-parser's season/episode extractor accepts directly.
        assert!(
            normalized.contains("S1E1-10 of 10"),
            "season pack not normalised to a parseable range: {normalized}"
        );
    }

    #[test]
    fn animated_partial_pack_normalises_second_season() {
        let normalized = normalizer().normalize(XMEN_S2, &tv_categories());
        assert!(
            normalized.contains("X-Men '97"),
            "apostrophe-year title lost: {normalized}"
        );
        assert!(
            normalized.contains("S2E1-2 of 9"),
            "second-season partial pack not normalised: {normalized}"
        );
    }

    fn empty_categories() -> BTreeSet<IndexerCategory> {
        BTreeSet::new()
    }

    fn movie_categories() -> BTreeSet<IndexerCategory> {
        let mut set = BTreeSet::new();
        set.insert(IndexerCategory::MoviesHD);
        set
    }

    // The raw Cyrillic marker must still trigger the TV rewrite pass, so the season pack normalises to a parseable range instead of leaking the `/ : 1 / : 1-8 8` residue that `strip_cyrillic` leaves once the markers go un-rewritten.
    #[test]
    fn unmapped_forum_season_pack_triggers_tv_rewrite() {
        let normalized = normalizer().normalize(
            "Alien: Earth / Сезон: 1 / Серии: 1-8 из 8 [2025, WEB-DL 1080p] MVO (Jaskier) + Original + Sub (Rus, Eng)",
            &empty_categories(),
        );
        assert!(normalized.contains("S1E1-8 of 8"), "got: {normalized}");
        assert!(normalized.contains("Alien: Earth"), "got: {normalized}");
        assert!(
            !normalized.contains("Сезон") && !normalized.contains("Серии"),
            "Cyrillic marker leaked: {normalized}"
        );
    }

    // Both the de-gate and the widened word alternation are needed to recover this one.
    #[test]
    fn unmapped_forum_singular_seriya_normalises() {
        let normalized = normalizer().normalize(
            "Supergirl / Сезон: 3 / Серия: 1-23 из 23 [2017, WEB-DL 720p] MVO (Good People) + Original",
            &empty_categories(),
        );
        assert!(normalized.contains("S3E1-23 of 23"), "got: {normalized}");
    }

    #[test]
    fn singular_seriya_with_tv_category_normalises() {
        let normalized = normalizer().normalize(
            "Supergirl / Сезон: 3 / Серия: 1-23 из 23 [2017, WEB-DL 720p] MVO (Good People) + Original",
            &tv_categories(),
        );
        assert!(normalized.contains("S3E1-23 of 23"), "got: {normalized}");
    }

    #[test]
    fn genitive_seriy_normalises() {
        let normalized = normalizer().normalize(
            "Peppa Pig / Сезон: 2 / Серий: 1-52 из 52 [2016, WEB-DL 1080p] Dub",
            &tv_categories(),
        );
        assert!(normalized.contains("S2E1-52 of 52"), "got: {normalized}");
    }

    #[test]
    fn plural_sezony_range_normalises() {
        let normalized = normalizer().normalize(
            "The Boys / Сезоны: 1-4 [2019-2024, WEB-DL 1080p] MVO (LostFilm) + Original",
            &tv_categories(),
        );
        assert!(normalized.contains("S1-4"), "got: {normalized}");
        assert!(
            !normalized.contains("Сезон"),
            "season word leaked: {normalized}"
        );
    }

    #[test]
    fn plural_epizody_normalises() {
        let normalized = normalizer().normalize(
            "Love, Death & Robots / Сезон: 3 / Эпизоды: 1-9 из 9 [2022, WEB-DL 1080p] Dub",
            &tv_categories(),
        );
        assert!(normalized.contains("S3E1-9 of 9"), "got: {normalized}");
    }

    #[test]
    fn vypuski_episode_form_still_normalises() {
        let normalized = normalizer().normalize(
            "Вечерний Ургант / Evening Urgant / Выпуски: 1-200 [2021, HDTV 720p] MVO",
            &tv_categories(),
        );
        assert!(normalized.contains("E1-200"), "got: {normalized}");
    }

    #[test]
    fn plural_serii_still_normalises() {
        let normalized = normalizer().normalize(
            "Some Show / Сезон: 4 / Серии: 1-9 из 9 [2022, WEB-DL 1080p] Dub",
            &tv_categories(),
        );
        assert!(normalized.contains("S4E1-9 of 9"), "got: {normalized}");
    }

    #[test]
    fn marker_free_movie_not_tv_triggered() {
        let normalized = normalizer().normalize(
            "Дюна: Часть вторая / Dune: Part Two (2024) BDRemux 2160p",
            &movie_categories(),
        );
        assert_eq!("Dune: Part Two (2024) BDRemux 2160p", normalized);
    }

    #[test]
    fn marker_free_unmapped_title_not_tv_triggered() {
        let normalized = normalizer().normalize(
            "Однажды в Голливуде / Once Upon a Time in Hollywood [2019, BDRemux 1080p]",
            &empty_categories(),
        );
        assert_eq!(
            "Once Upon a Time in Hollywood [2019, BDRemux 1080p]",
            normalized
        );
    }

    #[test]
    fn query_arg_reads_forum_id() {
        assert_eq!(Some("187".to_owned()), query_arg("tracker.php?f=187", "f"));
        assert_eq!(None, query_arg("tracker.php", "f"));
    }

    #[test]
    fn digits_parser_ignores_separators() {
        assert_eq!(1234, digits_u32("1 234"));
        assert_eq!(0, digits_u32("none"));
    }

    #[test]
    fn logged_in_element_means_authenticated() {
        assert!(!is_logged_out(
            r#"<html><body><span id="logged-in-username">user</span></body></html>"#
        ));
    }

    #[test]
    fn missing_logged_in_element_is_logged_out() {
        assert!(is_logged_out(
            r#"<html><body><form action="login.php"></form></body></html>"#
        ));
    }

    #[test]
    fn marker_text_without_the_element_is_still_logged_out() {
        // A hostile page that merely mentions the marker text (not as the
        // id'd element) must not be treated as authenticated.
        assert!(is_logged_out(
            r#"<html><body><p>id="logged-in-username" is the marker</p></body></html>"#
        ));
    }
}
