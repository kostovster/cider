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
