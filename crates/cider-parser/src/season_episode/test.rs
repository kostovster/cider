use super::{SeasonEpisode, SeasonSpan, extract, opens_word_marker, season_only, span};

fn toks(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|s| (*s).to_owned()).collect()
}

#[test]
fn empty_input_returns_default() {
    assert_eq!(SeasonEpisode::default(), extract(&toks(&[])));
}

#[test]
fn a_word_marker_opens_where_extract_reads_one() {
    // The lower-x form, and a season word once its number follows.
    for (raw, next) in [
        ("1x03", None),
        ("01x03", Some("720p")),
        ("Season", Some("3")),
        ("Season", Some("One")),
        ("Series", Some("2")),
        ("First", Some("Season")),
    ] {
        assert!(
            opens_word_marker(raw, next),
            "{raw:?} before {next:?} opens a marker",
        );
    }
}

#[test]
fn a_word_marker_needs_what_extract_needs() {
    // A bare season word is a title word, a studio `(2x2)` is not a clean
    // lower-x token, and a pixel dimension is no season.
    for (raw, next) in [
        ("Season", None),
        ("Season", Some("S01E01")),
        ("Season", Some("2012")),
        ("(2x2)", None),
        ("640x480", None),
        ("First", Some("Look")),
    ] {
        assert!(
            !opens_word_marker(raw, next),
            "{raw:?} before {next:?} opens no marker",
        );
    }
}

#[test]
fn matches_canonical_s07e08() {
    let expected = SeasonEpisode {
        season: Some(7),
        episodes: vec![8],
    };
    assert_eq!(
        expected,
        extract(&toks(&["The", "Rookie", "S07E08", "Wildfire"])),
    );
}

#[test]
fn matches_multi_episode_s03e07e08() {
    let expected = SeasonEpisode {
        season: Some(3),
        episodes: vec![7, 8],
    };
    assert_eq!(expected, extract(&toks(&["Series", "S03E07E08", "1080p"])));
}

#[test]
fn matches_range_s03e07_dash_e09() {
    let expected = SeasonEpisode {
        season: Some(3),
        episodes: vec![7, 8, 9],
    };
    assert_eq!(expected, extract(&toks(&["Series", "S03E07-E09"])));
}

#[test]
fn matches_split_s03_then_e01() {
    let expected = SeasonEpisode {
        season: Some(3),
        episodes: vec![1],
    };
    assert_eq!(expected, extract(&toks(&["Invincible", "S03", "E01"])));
}

#[test]
fn matches_lower_x_form() {
    let expected = SeasonEpisode {
        season: Some(1),
        episodes: vec![3],
    };
    assert_eq!(expected, extract(&toks(&["Show", "1x03"])));
}

#[test]
fn matches_lower_x_form_two_digit_season() {
    let expected = SeasonEpisode {
        season: Some(11),
        episodes: vec![3],
    };
    assert_eq!(expected, extract(&toks(&["Show", "11x03"])));
}

#[test]
fn matches_season_word_form() {
    let expected = SeasonEpisode {
        season: Some(5),
        episodes: Vec::new(),
    };
    assert_eq!(expected, extract(&toks(&["Pack", "Season", "5"])));
}

#[test]
fn matches_bare_sxx_with_no_episode() {
    let expected = SeasonEpisode {
        season: Some(5),
        episodes: Vec::new(),
    };
    assert_eq!(expected, extract(&toks(&["Pack", "S05", "Complete"])));
}

#[test]
fn ignores_when_no_pattern_matches() {
    assert_eq!(
        SeasonEpisode::default(),
        extract(&toks(&["just", "a", "title"]))
    );
}

#[test]
fn rejects_oversized_season() {
    // 4-digit season number should NOT match.
    assert_eq!(SeasonEpisode::default(), extract(&toks(&["S1000E01"])));
}

#[test]
fn lowercase_s_e_supported() {
    let expected = SeasonEpisode {
        season: Some(1),
        episodes: vec![2],
    };
    assert_eq!(expected, extract(&toks(&["show", "s01e02"])));
}

#[test]
fn matches_hyphen_glued_sxxeyy_token() {
    // "Show.Name.-S01E01-SDTV-GROUP" collapses to a single hyphen-glued
    // token "-S01E01-SDTV-GROUP": leading '-' before the marker, trailing
    // '-SDTV-GROUP' source/group suffix glued on.
    let expected = SeasonEpisode {
        season: Some(1),
        episodes: vec![1],
    };
    assert_eq!(
        expected,
        extract(&toks(&["Show", "Name", "-S01E01-SDTV-GROUP"]))
    );
}

#[test]
fn matches_sxxeyy_with_trailing_group_suffix() {
    // No leading hyphen, but a trailing "-GROUP" glued to the marker token.
    let expected = SeasonEpisode {
        season: Some(2),
        episodes: vec![5],
    };
    assert_eq!(expected, extract(&toks(&["Show", "S02E05-FLUX"])));
}

#[test]
fn range_still_parses_with_trailing_group_suffix() {
    // The '-E' range form must keep working alongside the new tolerance for
    // a trailing non-'E' '-' suffix: "-SDTV" terminates, "-E09" extends.
    let expected = SeasonEpisode {
        season: Some(3),
        episodes: vec![7, 8, 9],
    };
    assert_eq!(
        expected,
        extract(&toks(&["Series", "-S03E07-E09-SDTV-GROUP"]))
    );
}

#[test]
fn leading_hyphen_alone_does_not_match() {
    // A bare "-" token with no SxxEyy must not be coerced into a match.
    assert_eq!(SeasonEpisode::default(), extract(&toks(&["Show", "-"])));
}

#[test]
fn matches_bare_range_s6e1_dash_13() {
    // The `-13` tail runs to the token end, so it is an inclusive
    // season-pack range, not a glued group suffix.
    let expected = SeasonEpisode {
        season: Some(6),
        episodes: (1..=13).collect(),
    };
    assert_eq!(expected, extract(&toks(&["Show", "S6E1-13"])));
}

#[test]
fn matches_bare_range_with_of_tokens() {
    // `of 10` tokenises separately, leaving a clean `S1E1-10` marker.
    let expected = SeasonEpisode {
        season: Some(1),
        episodes: (1..=10).collect(),
    };
    assert_eq!(expected, extract(&toks(&["Show", "S1E1-10", "of", "10"])));
}

#[test]
fn matches_split_bare_range_e1_dash_6_of_6() {
    // Split `S1` + `E1-6` form: the bare range lives in the second token.
    let expected = SeasonEpisode {
        season: Some(1),
        episodes: (1..=6).collect(),
    };
    assert_eq!(expected, extract(&toks(&["Show", "S1", "E1-6", "of", "6"])));
}

#[test]
fn matches_multi_episode_then_bare_range_s03e07e08_dash_10() {
    // A multi-episode run followed by a bare range end; expansion runs
    // from the last listed episode (8) to the range end (10).
    let expected = SeasonEpisode {
        season: Some(3),
        episodes: vec![7, 8, 9, 10],
    };
    assert_eq!(expected, extract(&toks(&["Series", "S03E07E08-10"])));
}

#[test]
fn rejects_numeric_leading_glued_group_s02e05_dash_2hd() {
    // `-2HD` is a numeric-leading glued release group, not a range: its
    // digits do not run to the token end, so the whole match is rejected.
    assert_eq!(
        SeasonEpisode::default(),
        extract(&toks(&["Show", "S02E05-2HD"]))
    );
}

#[test]
fn rejects_glued_year_s01e01_dash_2020() {
    // A glued year `-2020` runs to the token end but would expand to 2019
    // episodes, breaching the per-token cap — reject the whole match.
    assert_eq!(
        SeasonEpisode::default(),
        extract(&toks(&["Show", "S01E01-2020"]))
    );
}

#[test]
fn bare_range_end_at_or_below_last_is_noop() {
    // Mirrors the `-Exx` branch: a range end at or below the last episode
    // is a silent no-op, leaving the listed episodes unchanged.
    let expected = SeasonEpisode {
        season: Some(2),
        episodes: vec![5],
    };
    assert_eq!(expected, extract(&toks(&["Show", "S02E05-3"])));
}

#[test]
fn matches_marker_with_trailing_paren() {
    // "(Game of Thrones S8E2)" leaves a trailing ')' glued to the marker.
    let expected = SeasonEpisode {
        season: Some(8),
        episodes: vec![2],
    };
    assert_eq!(expected, extract(&toks(&["Thrones", "S8E2)"])));
}

#[test]
fn matches_marker_with_trailing_colon() {
    let expected = SeasonEpisode {
        season: Some(8),
        episodes: vec![2],
    };
    assert_eq!(expected, extract(&toks(&["s8e2:", "A", "Knight"])));
}

#[test]
fn matches_marker_with_leading_paren() {
    let expected = SeasonEpisode {
        season: Some(2),
        episodes: vec![4],
    };
    assert_eq!(expected, extract(&toks(&["Dragon", "(S02E04", "Review)"])));
}

#[test]
fn bracketed_lower_x_requires_bare_token() {
    // The lower-x form matches the RAW token only, because trimming
    // makes it indistinguishable from non-marker uses — the Russian dub
    // studio tag `(2x2)` trims to a perfect `2x2`. The trade: a bracketed
    // real marker like `[2x02]` no longer matches either; the bare forms
    // (`2x02`, `3x7`, `11x03`) all still do.
    assert_eq!(
        SeasonEpisode::default(),
        extract(&toks(&["Fallout", "[2x02]"]))
    );
}

#[test]
fn parenthesised_dub_studio_tag_does_not_match() {
    // `(2x2)` is the Russian dub studio "2x2", not season 2 episode 2 —
    // the false positive that motivated the bare-token rule.
    assert_eq!(
        SeasonEpisode::default(),
        extract(&toks(&["He-Man", "[1984,", "BDRip]", "DVO", "(2x2)"]))
    );
}

#[test]
fn pixel_dimensions_do_not_match() {
    // `640x480` / `480x200` are resolution dimensions, not S640E480 /
    // S480E200: an x-form "season" above two digits is rejected.
    assert_eq!(
        SeasonEpisode::default(),
        extract(&toks(&["Zugan", "640x480", "AVC"]))
    );
    assert_eq!(
        SeasonEpisode::default(),
        extract(&toks(&["Departed", "HDRip", "480x200"]))
    );
}

#[test]
fn bare_single_digit_episode_x_form_still_matches() {
    // "The Rookie 3x7" (verbatim in the harvest) — a real bare x-form
    // marker with an unpadded episode. This is why the guard is the
    // bare-token rule, not an episode-padding rule.
    let expected = SeasonEpisode {
        season: Some(3),
        episodes: vec![7],
    };
    assert_eq!(expected, extract(&toks(&["The", "Rookie", "3x7"])));
}

#[test]
fn matches_leading_paren_split_pair() {
    // "(S4 E7 Quick Take)" — leading '(' on the season token, split from E.
    let expected = SeasonEpisode {
        season: Some(4),
        episodes: vec![7],
    };
    assert_eq!(expected, extract(&toks(&["Morty", "(S4", "E7", "Quick"])));
}

#[test]
fn matches_trailing_comma_split_pair() {
    // "DISCOVERY S04, E10 & E11" — trailing ',' on the season token.
    let expected = SeasonEpisode {
        season: Some(4),
        episodes: vec![10],
    };
    assert_eq!(expected, extract(&toks(&["DISCOVERY", "S04,", "E10"])));
}

#[test]
fn matches_dash_split_pair_single_token() {
    let expected = SeasonEpisode {
        season: Some(1),
        episodes: vec![11],
    };
    assert_eq!(expected, extract(&toks(&["Show", "S1-E11"])));
}

#[test]
fn matches_colon_split_pair_single_token() {
    // "Star Wars: Visions- S1:E1-9" — colon between season and episode, then
    // a bare season-pack range on the episode side.
    let expected = SeasonEpisode {
        season: Some(1),
        episodes: (1..=9).collect(),
    };
    assert_eq!(expected, extract(&toks(&["Visions-", "S1:E1-9"])));
}

#[test]
fn matches_season_word_with_quote_edges() {
    let expected = SeasonEpisode {
        season: Some(13),
        episodes: Vec::new(),
    };
    assert_eq!(expected, extract(&toks(&["\"Season", "13\"", "DVD"])));
}

#[test]
fn matches_spelled_season_and_episode() {
    // A title spelling out its episode names that episode, not the whole
    // season a bare `Season 14` would; the edge trim drops the
    // parens and the comma after the season number.
    for (season, episode, tokens) in [
        (14, 12, toks(&["(Season", "14,", "Episode", "12)"])),
        (3, 7, toks(&["Season", "3", "Episode", "7", "\"The"])),
        (2, 4, toks(&["Series", "2", "Episode", "4"])),
        (1, 0, toks(&["season", "1", "episode", "0"])),
    ] {
        let expected = SeasonEpisode {
            season: Some(season),
            episodes: vec![episode],
        };
        assert_eq!(
            expected,
            extract(&tokens),
            "{tokens:?} reads as its season and its one episode",
        );
    }
}

#[test]
fn a_spelled_episode_outside_the_one_season_one_episode_form_stays_season_only() {
    for (season, tokens) in [
        (14, toks(&["(Season", "14,", "Episode"])),
        (3, toks(&["Season", "3", "Episode", "Seven"])),
        (3, toks(&["Season", "3", "Episode", "5-6"])),
        (3, toks(&["Season", "3", "Episodes", "5"])),
        (1, toks(&["Season", "1-4", "Episode", "5"])),
        (1, toks(&["Seasons", "1", "Episode", "5"])),
        (3, toks(&["Season", "3", "Episode", "10000"])),
    ] {
        assert_eq!(
            season_only(season),
            extract(&tokens),
            "{tokens:?} is not one whole season number then one whole episode number, so it reads as the season alone",
        );
    }
}

#[test]
fn a_spelled_episode_under_an_out_of_range_season_reads_nothing() {
    for tokens in [
        toks(&["Season", "0", "Episode", "5"]),
        toks(&["Season", "1000", "Episode", "5"]),
    ] {
        assert_eq!(
            SeasonEpisode::default(),
            extract(&tokens),
            "{tokens:?} names a season outside 1..=999, so it reads nothing",
        );
    }
}

#[test]
fn matches_marker_before_comma_episode_list() {
    // "S1E4-E6,8-11" — the comma starts a disjoint list we do not expand;
    // the leading E4-E6 run is kept rather than the whole match rejected.
    let expected = SeasonEpisode {
        season: Some(1),
        episodes: vec![4, 5, 6],
    };
    assert_eq!(expected, extract(&toks(&["Show", "S1E4-E6,8-11"])));
}

#[test]
fn matches_trailing_comma_episode_range() {
    // "S8E1-E19, 21 21" — the marker token carries a trailing comma; the
    // "21" list tail tokenises separately and is not expanded.
    let expected = SeasonEpisode {
        season: Some(8),
        episodes: (1..=19).collect(),
    };
    assert_eq!(expected, extract(&toks(&["Family", "S8E1-E19,", "21"])));
}

#[test]
fn dash_between_season_and_non_e_does_not_match() {
    // The separator skip only fires before an 'E'; "S1-2" (a season range)
    // must not be coerced into a season/episode marker.
    assert_eq!(SeasonEpisode::default(), extract(&toks(&["Show", "S1-2"])));
}

#[test]
fn matches_spelled_cardinal_season() {
    assert_eq!(
        season_only(1),
        extract(&toks(&["Fallout", "Season", "One"]))
    );
    assert_eq!(
        season_only(15),
        extract(&toks(&["Family", "Guy", "Season", "Fifteen"]))
    );
}

#[test]
fn matches_spelled_ordinal_before_keyword() {
    assert_eq!(
        season_only(1),
        extract(&toks(&["Complete", "First", "Season"]))
    );
    assert_eq!(
        season_only(2),
        extract(&toks(&["Nuka", "Break", "Second", "Season"]))
    );
}

#[test]
fn matches_glued_digit_season() {
    assert_eq!(season_only(2), extract(&toks(&["Season2", "Japanese"])));
}

#[test]
fn matches_season_range_takes_first() {
    assert_eq!(
        season_only(1),
        extract(&toks(&["invincible", "Season", "1-4", "CIAs"]))
    );
}

#[test]
fn matches_bare_season_span_takes_first() {
    assert_eq!(
        season_only(1),
        extract(&toks(&["Show", "S01-S04", "1080p"])),
        "S01-S04 reads its first season, 1",
    );
    assert_eq!(
        season_only(2),
        extract(&toks(&["Show", "s2-s3"])),
        "s2-s3 reads its first season, 2",
    );
    for reversed in ["S04-S02", "S03-S03", "S01-S1000"] {
        assert_eq!(
            SeasonEpisode::default(),
            extract(&toks(&["Show", reversed])),
            "{reversed} is no span, so it reads no season",
        );
    }
}

#[test]
fn a_span_opens_at_the_first_marker_only() {
    assert_eq!(
        Some(SeasonSpan::COMPLETE),
        span(&toks(&["Show", "Complete", "Series", "1080p"])),
        "Complete Series with no marker spans every regular season",
    );
    for tokens in [
        toks(&["Show", "S01E01", "S01-S04"]),
        toks(&["Show", "Seasons", "1", "and"]),
        toks(&["Show", "Seasons", "1", "or", "2"]),
        toks(&["Show", "Season", "999", "and", "1000"]),
    ] {
        assert_eq!(
            None,
            span(&tokens),
            "{tokens:?} opens no span at its first marker",
        );
    }
}

#[test]
fn matches_season_conjunction_takes_first() {
    assert_eq!(
        season_only(1),
        extract(&toks(&["Machina", "Seasons", "1", "and", "2"]))
    );
}

#[test]
fn matches_british_series_with_number() {
    assert_eq!(season_only(1), extract(&toks(&["Gormiti", "SERIES", "1"])));
}

#[test]
fn series_without_number_does_not_match() {
    // "Xbox Series X" (a console, verbatim in the junk data) must not read
    // as a season: the British Series keyword needs a numeric follower.
    assert_eq!(
        SeasonEpisode::default(),
        extract(&toks(&["Xbox", "Series", "X"]))
    );
    assert_eq!(SeasonEpisode::default(), extract(&toks(&["Series", "X|S"])));
}

#[test]
fn original_series_soundtrack_does_not_match() {
    // A music-soundtrack "... Original Series Soundtrack ..." has no numeric
    // follower for the keyword and must not fabricate a season.
    assert_eq!(
        SeasonEpisode::default(),
        extract(&toks(&["Original", "Series", "Soundtrack"]))
    );
}

#[test]
fn season_word_trailing_non_dash_is_not_a_season() {
    // "Season 4K" — the digits are not the whole token and not a range, so
    // the trailing "K" blocks a spurious season match.
    assert_eq!(
        SeasonEpisode::default(),
        extract(&toks(&["Show", "Season", "4K", "UHD"]))
    );
}
