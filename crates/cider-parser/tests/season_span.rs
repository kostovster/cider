// allow-reason: tests build their expected spans; a wrong one should crash the test loudly.
#![allow(clippy::expect_used)]

use cider_parser::{SeasonSpan, parse, season_span_of};
use proptest::prelude::*;

fn range(first: u16, last: u16) -> SeasonSpan {
    SeasonSpan::range(first, last).expect("first is below last")
}

#[test]
fn season_1_4_reads_a_span_and_keeps_season_1() {
    let name = "invincible - Season 1-4 CIAs";
    assert_eq!(
        Some(range(1, 4)),
        season_span_of(name),
        "{name} spans seasons 1 to 4",
    );
    assert_eq!(Some(1), parse(name).season, "{name} reads season 1");
}

#[test]
fn complete_series_reads_a_complete_span() {
    for name in [
        "Breaking.Bad.Complete.Series.1080p.BluRay.x264-GROUP",
        "Breaking Bad The Complete Series 1080p BluRay",
        "Breaking Bad - COMPLETE SERIES (2008-2013) 720p",
    ] {
        assert_eq!(Some(SeasonSpan::COMPLETE), season_span_of(name), "{name}");
        assert_eq!(None, parse(name).season, "{name} names no season");
    }
}

#[test]
fn s05_complete_reads_no_span() {
    for name in [
        "Pack S05 Complete",
        "Pantheon.S02.COMPLETE.1080p.AMZN.WEB-DL.DD5.1.H.264-PlayWEB[TGx]",
    ] {
        assert_eq!(None, season_span_of(name), "{name} is one season");
    }
}

#[test]
fn complete_first_season_reads_no_span() {
    for name in [
        "Fallout: Nuka Break - Complete First Season",
        "South Park - \"The Complete First Season\" DVD ISO",
        "Show Complete Series 2 1080p WEB-DL",
    ] {
        assert_eq!(None, season_span_of(name), "{name} is one season");
    }
}

#[test]
fn every_span_form_reads_its_seasons_and_its_first_season() {
    for (name, span, first) in [
        ("invincible - Season 1-4 CIAs", range(1, 4), 1),
        ("Show Seasons 2-5 1080p WEB-DL", range(2, 5), 2),
        ("The Legend Of Vox Machina Seasons 1 and 2", range(1, 2), 1),
        ("Show.Series.3-4.720p.HDTV", range(3, 4), 3),
        (
            "Breaking.Bad.S01-S04.1080p.BluRay.x264-GROUP",
            range(1, 4),
            1,
        ),
        ("Breaking Bad S01-S02 1080p WEB-DL", range(1, 2), 1),
        ("breaking.bad.s02-s05.720p", range(2, 5), 2),
        ("Show [S01-S03] 1080p", range(1, 3), 1),
    ] {
        assert_eq!(Some(span), season_span_of(name), "{name} spans {span:?}");
        assert_eq!(
            Some(first),
            parse(name).season,
            "{name} reads its first season, {first}",
        );
    }
}

#[test]
fn a_name_that_spans_nothing_reads_no_span() {
    for name in [
        "Breaking.Bad.S03.1080p.WEB-DL.x264-FLUX",
        "Breaking.Bad.S03E07.1080p.WEB-DL.x264-FLUX",
        "Breaking.Bad.S01E01-E08.1080p",
        "Show S1-2 1080p",
        "Show S04-S02 1080p",
        "Show S03-S03 1080p",
        "Show Season 4-2 1080p",
        "Show Seasons 1 and 3",
        "Show Season 1-4K UHD",
        "Breaking.Bad.1080p.WEB-DL",
        "Complete Works 1080p",
    ] {
        assert_eq!(None, season_span_of(name), "{name} spans no seasons");
    }
}

#[test]
fn a_range_needs_its_first_season_below_its_last() {
    assert_eq!(None, SeasonSpan::range(3, 3), "one season is no range");
    assert_eq!(None, SeasonSpan::range(4, 2), "a reversed pair is no range");
    assert!(
        SeasonSpan::range(2, 3).is_some(),
        "seasons 2 to 3 are a range"
    );
}

#[test]
fn a_span_covers_its_seasons_and_complete_covers_every_regular_season() {
    let span = range(2, 4);
    assert_eq!(
        vec![false, false, true, true, true, false],
        (0..=5)
            .map(|season| span.covers(season))
            .collect::<Vec<_>>(),
        "seasons 2 to 4 hold seasons 2, 3 and 4 only",
    );
    assert_eq!(
        vec![false, true, true, true],
        [0, 1, 7, 999]
            .into_iter()
            .map(|season| SeasonSpan::COMPLETE.covers(season))
            .collect::<Vec<_>>(),
        "a complete series holds every season but the specials",
    );
}

#[test]
fn an_over_long_name_reads_no_span() {
    let name = format!("Show S01-S04 {}", "x".repeat(5 * 1024));
    assert_eq!(
        None,
        season_span_of(&name),
        "a name past the 4 KiB limit reads nothing"
    );
}

proptest! {
    #[test]
    fn a_name_with_a_range_reads_its_first_season(
        title in prop::sample::select(vec![
            "Breaking Bad",
            "The Office",
            "Doctor.Who.2005",
            "Open Season",
            "Stranger Things",
            "Great Greek Myths",
        ]),
        first in 1_u16..=40,
        extra in 1_u16..=20,
        form in 0_usize..4,
        tail in prop::sample::select(vec!["", " 1080p WEB-DL", ".720p.HDTV.x264-GRP", " [BluRay]"]),
    ) {
        let last = first + extra;
        let marker = match form {
            0 => format!("S{first:02}-S{last:02}"),
            1 => format!("Season {first}-{last}"),
            2 => format!("Seasons {first}-{last}"),
            _ => format!("s{first}-s{last}"),
        };
        let name = format!("{title} {marker}{tail}");
        let span = season_span_of(&name);
        prop_assert_eq!(SeasonSpan::range(first, last), span, "{}", name);
        prop_assert_eq!(Some(first), parse(&name).season, "{}", name);
    }
}
