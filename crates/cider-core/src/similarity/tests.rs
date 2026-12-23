#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use super::{
    MAX_RELEASE_NAME_BYTES, SeriesAlias, SeriesAliasError, SeriesTitleKey, TargetTitles,
    TitledAlbum, TitledSeries, TitledWork, clean_title, is_disc_image_or_3d_for_target,
    is_disc_image_or_3d_past_title, is_promo_content_for_target, is_promo_content_past_title,
    jaro_winkler, normalize, normalize_file_name, release_names_the_album,
    release_names_the_series, series_years_agree, title_carries_extra_tokens, title_tokens,
};
use crate::ReleaseType;

// A table of the rule's accepting shapes; the ciderd loop tests over the fixture itself are the corpus's authority.
const CORPUS_SERIES_NAMES: &[(&str, Option<u16>, &str)] = &[
    ("Fallout", Some(2024), "Fallout 2024"),
    ("House of the Dragon", Some(2022), "House of the Dragon"),
    ("Lanterns", Some(2026), "Lanterns 2026"),
    ("Lanterns", Some(2026), "Lanterns"),
    ("MobLand", Some(2025), "MobLand"),
    ("President Curtis", Some(2026), "President Curtis"),
    ("Rick and Morty", Some(2013), "Rick And Morty"),
    ("Rick and Morty", Some(2013), "Rick and Morty /"),
    ("Rick and Morty", Some(2013), "Rick and Morty"),
    ("Secret Level", Some(2024), "Secret Level"),
    ("South Park", Some(1997), "South Park"),
    (
        "Star Trek: Strange New Worlds",
        Some(2022),
        "Star Trek Strange New Worlds",
    ),
    ("Star Wars: Visions", Some(2021), "Star Wars Visions"),
    ("Terminator Zero", Some(2024), "Terminator Zero"),
    ("The Gentlemen", Some(2024), "The Gentlemen 2024"),
    ("The Gentlemen", Some(2024), "The Gentlemen"),
    ("The Terror", Some(2018), "The Terror"),
    (
        "Gordon Ramsay: Uncharted",
        Some(2019),
        "Gordon Ramsay Uncharted",
    ),
    ("The Mighty Nein", Some(2025), "The Mighty Nein /"),
    ("X-Men '97", Some(2024), "X-Men '97 /"),
    ("X-Men '97", Some(2024), "X-Men '97"),
    ("X-Men '97", Some(2024), "X-Men 97"),
    ("X-Men '97", Some(2024), "X-men 97 2024"),
    ("Ugly Americans", Some(2010), "Ugly Americans /"),
    ("Ugly Americans", Some(2010), "Ugly Americans"),
    ("Silo", Some(2023), "Silo (2023)"),
    ("Silo", Some(2023), "Silo 2023"),
    ("Silo", Some(2023), "Silo"),
    ("Cape Fear", Some(2026), "Cape Fear"),
    ("Lucky", Some(2026), "Lucky 2026"),
    ("Samurai Jack", Some(2001), "Samurai Jack"),
    ("Stranger Things", Some(2016), "Stranger Things"),
    ("The Office (US)", Some(2005), "The Office US"),
    ("The Office", Some(2005), "The Office US"),
    ("Doctor Who", Some(2005), "Doctor Who 2005"),
    ("Doctor Who (2005)", Some(2005), "Doctor Who 2005"),
    ("The Terror", Some(2018), "The Terror 2018"),
    (
        "Marvel's Agents of S.H.I.E.L.D.",
        Some(2013),
        "Marvels Agents of S H I E L D",
    ),
    (
        "Marvel's Agents of S.H.I.E.L.D.",
        Some(2013),
        "Marvels Agents of SHIELD",
    ),
    ("Grey's Anatomy", Some(2005), "Greys Anatomy"),
    (
        "Law & Order: Special Victims Unit",
        Some(1999),
        "Law and Order Special Victims Unit",
    ),
    ("Mr. Robot", Some(2015), "Mr Robot"),
    ("The Terror", Some(2018), "the terror"),
    (
        "Stranger Things",
        Some(2016),
        "Очень странные дела / Stranger Things /",
    ),
];

const CORPUS_OTHER_SHOW_NAMES: &[(&str, Option<u16>, &str)] = &[
    (
        "The Terror",
        Some(2018),
        "Outback Terror The Falconio Murder",
    ),
    (
        "The Terror",
        Some(2018),
        "Turning Point 9 11 and the War on Terror",
    ),
    ("The Terror", Some(2018), "The Ghost Town Terror"),
    (
        "Stranger Things",
        Some(2016),
        "Stranger Things Tales from 85",
    ),
    ("Lanterns", Some(2026), "Outrageous Pumpkins"),
    ("The Walking Dead", Some(2010), "The Walking Dead Dead City"),
    (
        "The Walking Dead",
        Some(2010),
        "The Walking Dead Daryl Dixon",
    ),
    ("Rick and Morty", Some(2013), "Rick and Morty The Anime"),
    (
        "Law & Order",
        Some(1990),
        "Law and Order Special Victims Unit",
    ),
    ("Lost", Some(2004), "Lost in Space 2018"),
    ("The Terror", Some(2018), "Terror Lake Drive"),
    ("Doctor Who", Some(2005), "Doctor Who 1963"),
    ("The Office (US)", Some(2005), "The Office UK"),
    (
        "Stranger Things",
        Some(2016),
        "Очень странные дела: Байки из 85-го / Stranger Things: Tales from '85 /",
    ),
];

const ALBUM_RELEASE_NAMES: &[(&str, &str, &str)] = &[
    (
        "Pink Floyd",
        "Animals",
        "Pink Floyd - Animals (1977) [FLAC]",
    ),
    (
        "Led Zeppelin",
        "Led Zeppelin II",
        "Led Zeppelin - Led Zeppelin II (1969) [FLAC]",
    ),
    (
        "Led Zeppelin",
        "Led Zeppelin",
        "Led Zeppelin - Led Zeppelin (1969) [FLAC]",
    ),
    ("Queen", "Jazz", "Queen - Jazz (1978) [FLAC]"),
    ("Queen", "Jazz", "Queen-Jazz-WEB-2011-ENRiCH"),
    ("Genesis", "Duke", "Genesis - Duke (1980) [FLAC]"),
    ("Queen", "Jazz", "Queen_-_Jazz-(Remastered)-WEB-2011-ENRiCH"),
    (
        "Pink Floyd",
        "Animals",
        "(Progressive Rock) Pink Floyd - Animals - 1977, FLAC (tracks+.cue), lossless",
    ),
    (
        "Pink Floyd",
        "Animals",
        "Pink Floyd - 1977 - Animals [FLAC]",
    ),
    (
        "Pink Floyd",
        "Animals",
        "(1977) Pink Floyd - Animals [FLAC]",
    ),
    ("Pink Floyd", "Animals", "pink.floyd.animals.1977.flac"),
    (
        "Pink Floyd",
        "Animals",
        "Pink Floyd - Animals 1977 Vinyl Rip 24bit 96khz",
    ),
    ("Queen", "Jazz", "Queen - Jazz Deluxe Edition 2CD 2011 FLAC"),
    (
        "Motörhead",
        "Ace of Spades",
        "Motorhead-Ace_Of_Spades-REMASTERED-2005-GROUP",
    ),
    (
        "Björk",
        "Homogenic",
        "Bjork - Homogenic (1997) [FLAC 24-96]",
    ),
    (
        "Simon & Garfunkel",
        "Bookends",
        "Simon and Garfunkel - Bookends (1968) [FLAC]",
    ),
    (
        "Guns N' Roses",
        "Appetite for Destruction",
        "Guns N Roses - Appetite For Destruction (1987) [MP3 320]",
    ),
    (
        "R.E.M.",
        "Automatic for the People",
        "REM - Automatic for the People (1992) [FLAC]",
    ),
    (
        "The Beatles",
        "Abbey Road",
        "Beatles - Abbey Road (1969) [FLAC]",
    ),
    (
        "Pink Floyd",
        "The Dark Side of the Moon",
        "Pink Floyd - Dark Side Of The Moon 1973 FLAC",
    ),
    ("Van Halen", "1984", "Van Halen - 1984 (1984) [FLAC]"),
    (
        "Oasis",
        "(What's the Story) Morning Glory?",
        "Oasis - (What's The Story) Morning Glory? (1995) [FLAC]",
    ),
    (
        "Oasis",
        "(What's the Story) Morning Glory?",
        "Oasis-Whats_The_Story_Morning_Glory-Remastered-2014-GROUP",
    ),
    (
        "Oasis",
        "(What's the Story) Morning Glory?",
        "Oasis - (What's The Story) Morning Glory [2014 Remaster] [3CD Chasing the Sun Edition]",
    ),
    (
        "Fleetwood Mac",
        "Rumours",
        "Fleetwood Mac - Rumours 35th Anniversary Edition 2013 FLAC",
    ),
    (
        "Pink Floyd",
        "Animals",
        "Pink Floyd - Animals - 1977, FLAC (tracks), 24 bit/44.1 kHz",
    ),
    (
        "Pink Floyd",
        "Animals",
        "Pink Floyd - Animals UK 1st Press Vinyl Rip 24/88.2 FLAC",
    ),
    (
        "Pink Floyd",
        "Animals",
        "Pink Floyd - Animals (1977) FLAC EAC",
    ),
    (
        "Pink Floyd",
        "Animals",
        "Pink Floyd - Animals 1977 MFSL FLAC",
    ),
    (
        "Pink Floyd",
        "Animals",
        "Pink Floyd - Animals [FLAC] Lossless Music",
    ),
    (
        "Pink Floyd",
        "Animals",
        "Pink Floyd - Animals (2018 Remix) (2018) Mp3 320kbps [PMEDIA] \u{2b50}\u{fe0f}",
    ),
    (
        "Pink Floyd",
        "Animals",
        "Pink Floyd - Animals (1977) MP3@320",
    ),
    (
        "Pink Floyd",
        "Animals",
        "Pink Floyd - Animals (1977) FLAC 24 96",
    ),
    ("Van Halen", "5150", "Van Halen - 1984 - 5150 [FLAC]"),
    (
        "George Harrison",
        "The Concert for Bangladesh (Live)",
        "George Harrison - The Concert for Bangladesh (Live) [FLAC]",
    ),
];

const OTHER_ALBUM_RELEASE_NAMES: &[(&str, &str, &str)] = &[
    (
        "Led Zeppelin",
        "Led Zeppelin II",
        "Led Zeppelin - Led Zeppelin (1969) [FLAC]",
    ),
    (
        "Led Zeppelin",
        "Led Zeppelin",
        "Led Zeppelin - Led Zeppelin II (1969) [FLAC]",
    ),
    (
        "Led Zeppelin",
        "Led Zeppelin",
        "Led_Zeppelin-Led_Zeppelin_II-REMASTERED-2014-GROUP",
    ),
    (
        "Queen",
        "Jazz",
        "Queen Latifah - Trav'lin' Light (2007) [Jazz] [FLAC]",
    ),
    ("Queen", "Jazz", "Queen - Greatest Hits [Jazz]"),
    (
        "Pink Floyd",
        "Animals",
        "Pink Floyd - Discography (1967-2014) [FLAC]",
    ),
    (
        "Pink Floyd",
        "Animals",
        "Pink Floyd - Animals + Wish You Were Here (2CD) [FLAC]",
    ),
    (
        "Pink Floyd",
        "Animals",
        "Pink Floyd - Animals Live 1977 FLAC",
    ),
    (
        "Pink Floyd",
        "Animals",
        "Pink Floyd - Animals Deluxe - Live At Knebworth",
    ),
    ("Genesis", "Duke", "Genesis - Duke 1980 Singles"),
    (
        "Michael Jackson",
        "Thriller",
        "Michael_Jackson-Thriller-CDM-1983-GROUP",
    ),
    ("Pink Floyd", "Animals", "Animals (1977) [FLAC]"),
    ("Pink Floyd", "Animals", "Pink Floyd (1977) [FLAC]"),
    (
        "Led Zeppelin",
        "Led Zeppelin",
        "Led Zeppelin - Led Zeppelin 2 (1969) [FLAC]",
    ),
    (
        "Led Zeppelin",
        "Led Zeppelin",
        "Led Zeppelin - Led Zeppelin 1969 FLAC 2",
    ),
    ("Van Halen", "1984", "Van Halen - 1984 - 5150 [FLAC]"),
    ("Chicago", "Chicago", "Chicago - Chicago 16 (1982) [FLAC]"),
    ("Chicago", "Chicago", "Chicago - Chicago 16 FLAC"),
    (
        "Various Artists",
        "Now That's What I Call Music!",
        "Now That's What I Call Music! 48",
    ),
    (
        "Various Artists",
        "Now That's What I Call Music!",
        "Various Artists - Now That's What I Call Music! 48 (2001) [FLAC]",
    ),
    ("Queen", "Jazz", "Queen-Jazz-WEB-FLAC-Live"),
    ("Queen", "Jazz", "Queen-Jazz-WEB-FLAC-Demos"),
    ("Queen", "Jazz", "Queen-Jazz-2CD-Live"),
    (
        "Led Zeppelin",
        "Led Zeppelin",
        "Led Zeppelin - Led Zeppelin (Live At The Olympia)",
    ),
    (
        "Led Zeppelin",
        "Led Zeppelin",
        "Led Zeppelin - Led Zeppelin (Live Bootleg) [FLAC]",
    ),
    (
        "Led Zeppelin",
        "Led Zeppelin",
        "Led Zeppelin - Led Zeppelin (Tribute) [FLAC]",
    ),
    (
        "Led Zeppelin",
        "Led Zeppelin",
        "Led Zeppelin - Led Zeppelin (Karaoke Version) [FLAC]",
    ),
];

fn undated(title: &str) -> TitledWork<'_> {
    TitledWork { title, year: None }
}

const fn dated(title: &str, year: u16) -> TitledWork<'_> {
    TitledWork {
        title,
        year: Some(year),
    }
}

const fn series(title: &str, year: Option<u16>) -> TitledSeries<'_> {
    aliased(title, year, &[])
}

const fn aliased<'series>(
    title: &'series str,
    year: Option<u16>,
    aliases: &'series [SeriesAlias],
) -> TitledSeries<'series> {
    TitledSeries {
        title,
        original_title: None,
        year,
        aliases,
    }
}

fn alias(title: &str, year: Option<u16>) -> SeriesAlias {
    SeriesAlias::new(title, year).expect("a valid alias")
}

const fn album<'album>(artist: &'album str, title: &'album str) -> TitledAlbum<'album> {
    TitledAlbum {
        artist,
        title,
        release_type: ReleaseType::Album,
    }
}

const fn live_album<'album>(artist: &'album str, title: &'album str) -> TitledAlbum<'album> {
    TitledAlbum {
        artist,
        title,
        release_type: ReleaseType::Live,
    }
}

#[test]
fn promo_markers_are_recognised_across_their_shapes() {
    for (target, title) in [
        ("The Odyssey", "The Odyssey The Making Of An Epic 2026"),
        ("Moana 2", "Moana 2 Opening Logos 2026 1080p"),
        ("Moana 2", "Moana 2 Digital Cinema Endings 2026"),
        ("Some Movie", "Some Movie 2026 Behind The Scenes"),
        ("Some Movie", "Some Movie 2026 Featurette"),
        ("Some Movie", "Some Movie Official Trailer 2026"),
        ("Some Movie", "Some Movie 2026 Deleted Scenes"),
        // The fold sees through punctuation, so a marker cannot hide behind it.
        ("Some Movie", "Some Movie (2026) - Making-of"),
    ] {
        assert!(
            is_promo_content_for_target(title, &TargetTitles::new([target])),
            "expected promo marker in {title}"
        );
    }
}

#[test]
fn a_marker_the_target_title_owns_never_fires() {
    // The release-identity gate must never drop the feature itself.
    for (target, title) in [
        (
            "The Interview",
            "The Interview 2014 1080p BluRay x264-SPARKS",
        ),
        ("Trailer Park Boys", "Trailer Park Boys S01E03 1080p WEB"),
        ("Interviews", "Various Artists - Interviews 2020 FLAC"),
        ("The Trailer Park", "Show S01E03 The Trailer Park 1080p WEB"),
    ] {
        assert!(
            !is_promo_content_for_target(title, &TargetTitles::new([target])),
            "expected {title} to survive for {target}"
        );
    }
}

#[test]
fn a_promo_phrase_fires_through_a_targets_own_marker_word() {
    // The exemption is what makes `Trailer Park Boys S01E03` acquirable, and
    // it would otherwise make the series' own promos permanently acquirable
    // too — the word rule can never fire on a word the target owns.
    assert!(is_promo_content_for_target(
        "Trailer Park Boys S02 Official Trailer 1080p",
        &TargetTitles::new(["Trailer Park Boys"])
    ));
    assert!(!is_promo_content_for_target(
        "Trailer Park Boys S01E03 1080p WEB",
        &TargetTitles::new(["Trailer Park Boys"])
    ));
}

#[test]
fn a_marker_outside_every_matched_run_fires_even_when_the_target_owns_it() {
    // The exemption is positional, not a bag of words: a series called
    // *Trailer Park Boys* owns `trailer`, and a global exemption would make
    // its own trailers permanently indistinguishable from its episodes.
    let target = TargetTitles::new(["Trailer Park Boys"]);
    assert!(is_promo_content_for_target(
        "Trailer.Park.Boys.S01E03.1080p.WEB.Trailer",
        &target
    ));
    assert!(!is_promo_content_for_target(
        "Trailer.Park.Boys.S01E03.1080p.WEB",
        &target
    ));
}

#[test]
fn a_disc_image_or_3d_marker_fires_only_outside_the_title() {
    let matrix = TargetTitles::new(["The Matrix"]);
    assert!(
        is_disc_image_or_3d_for_target("The.Matrix.1999.1080p.COMPLETE.UHD.BLU-RAY-GRP", &matrix),
        "a complete UHD Blu-ray past the title fires"
    );
    assert!(
        is_disc_image_or_3d_past_title("The.Matrix.1999.1080p.BluRay.H-SBS.x264-GRP", "The Matrix"),
        "a half-SBS past the title run fires"
    );
    assert!(
        !is_disc_image_or_3d_for_target(
            "The.ISO.Files.2019.1080p.WEB-DL",
            &TargetTitles::new(["The ISO Files"])
        ),
        "the target's own ISO never fires"
    );
    assert!(
        !is_disc_image_or_3d_past_title("The.ISO.Files.2019.1080p.WEB-DL", "The ISO Files"),
        "an ISO inside the title run never fires"
    );
    assert!(
        !is_disc_image_or_3d_for_target("The.Matrix.1999.1080p.BluRay.x264-SPARKS", &matrix),
        "an encode names no marker"
    );
}

#[test]
fn a_complete_blu_ray_is_a_disc_set_only_when_no_encode_codec_is_named() {
    let show = TargetTitles::new(["Show"]);
    for title in [
        "Show.S01.COMPLETE.BLURAY-GRP",
        "Show.2019.2160p.COMPLETE.UHD.BLURAY.HEVC.TrueHD.7.1-GRP",
        "Show.2019.1080p.COMPLETE.BLURAY.AVC.DTS-HD.MA.5.1-GRP",
    ] {
        assert!(
            is_disc_image_or_3d_for_target(title, &show),
            "{title} is a disc set"
        );
    }
    for title in [
        "Show.S01.Complete.BluRay.1080p.x264-GRP",
        "Show.S01.Complete.BluRay.2160p.x265-GRP",
        "Show.S01.COMPLETE.BLURAY.1080p.H.264-GRP",
        "Show.S01.COMPLETE.BLU-RAY.720p.h265-GRP",
    ] {
        assert!(
            !is_disc_image_or_3d_for_target(title, &show),
            "{title} is an encoded pack"
        );
    }
}

#[test]
fn a_marker_that_is_the_release_group_never_fires() {
    let matrix = TargetTitles::new(["The Matrix"]);
    for title in [
        "The.Matrix.1999.1080p.BluRay.x264-ISO",
        "The.Matrix.1999.1080p.BluRay.x264-3D",
        "The.Matrix.1999.1080p.BluRay.x264-MVC[rarbg]",
    ] {
        assert!(
            !is_disc_image_or_3d_for_target(title, &matrix),
            "{title}: the group is no copy form"
        );
        assert!(
            !is_disc_image_or_3d_past_title(title, "The Matrix"),
            "{title}: the group is no copy form, free-text"
        );
    }
    assert!(
        is_disc_image_or_3d_for_target("The.Matrix.1999.1080p.BluRay.3D-GRP", &matrix),
        "a marker the group is glued to still fires"
    );
}

#[test]
fn a_3_d_title_owns_its_3d_spelled_release() {
    for (target, title) in [
        (
            "Spy Kids 3-D: Game Over",
            "Spy.Kids.3D.Game.Over.2003.1080p.BluRay.x264-GRP",
        ),
        ("Jaws 3-D", "Jaws.3D.1983.1080p.BluRay.x264-GRP"),
        (
            "Spy Kids 3D: Game Over",
            "Spy.Kids.3-D.Game.Over.2003.1080p.BluRay.x264-GRP",
        ),
    ] {
        assert!(
            !is_disc_image_or_3d_for_target(title, &TargetTitles::new([target])),
            "{title} is {target} itself"
        );
    }
    assert!(
        is_disc_image_or_3d_for_target(
            "Jaws.3D.1983.1080p.BluRay.HSBS.x264-GRP",
            &TargetTitles::new(["Jaws 3-D"])
        ),
        "a half-SBS of the 3-D title still fires"
    );
}

#[test]
fn title_tokens_is_the_one_fold_every_comparison_shares() {
    // Lowercased, punctuation collapsed, hyphens split, apostrophes elided —
    // the properties every caller of this fold depends on lining up.
    assert_eq!(
        vec!["star", "trek", "strange", "new", "worlds"],
        title_tokens("Star Trek: Strange New Worlds")
    );
    assert_eq!(vec!["x", "men", "97"], title_tokens("X-Men '97"));
    assert_eq!(
        vec!["show", "s01e03", "the", "trailer", "park"],
        title_tokens("Show.S01E03.The.Trailer.Park")
    );
    assert_eq!(vec!["tom", "and", "jerry"], title_tokens("Tom&Jerry"));
    assert!(title_tokens("   ").is_empty());
}

#[test]
fn target_titles_drop_the_ones_that_fold_to_nothing() {
    assert!(TargetTitles::new(["", "   ", "..."]).is_empty());
    assert!(!TargetTitles::new(["", "Breaking Bad"]).is_empty());
}

#[test]
fn a_marker_outside_the_target_title_still_fires() {
    assert!(is_promo_content_for_target(
        "The Interview 2014 1080p Featurette",
        &TargetTitles::new(["The Interview"])
    ));
    // An exemption is per-token, so a second, unowned marker still fires.
    assert!(is_promo_content_for_target(
        "Trailer Park Boys S01E03 Bloopers",
        &TargetTitles::new(["Trailer Park Boys"])
    ));
}

#[test]
fn a_phrase_marker_fires_whatever_the_target_is() {
    assert!(is_promo_content_for_target(
        "The Making Of The Odyssey",
        &TargetTitles::new(["The Making Of The Odyssey"])
    ));
    assert!(is_promo_content_past_title(
        "The Making Of The Odyssey",
        "The Making Of The Odyssey"
    ));
}

#[test]
fn a_target_less_check_judges_only_past_the_title_run() {
    // `parsed_title` is what `cider_parser::title_of` recovers: the run
    // before the year or the first quality tag.
    assert!(!is_promo_content_past_title(
        "The Interview 2014 1080p BluRay x264-SPARKS",
        "The Interview"
    ));
    assert!(!is_promo_content_past_title(
        "Show S01E03 The Trailer Park 1080p WEB",
        "Show S01E03 The Trailer Park"
    ));
    assert!(is_promo_content_past_title(
        "Movie 2014 TRAILER 1080p",
        "Movie"
    ));
    assert!(is_promo_content_past_title(
        "Some Movie 1080p WEB Sample",
        "Some Movie"
    ));
}

#[test]
fn a_target_less_check_is_a_no_op_without_a_year_or_quality_tag() {
    // Accepted, deliberate residual: `title_of` cuts at the year or
    // the first quality tag and at nothing else, so a name carrying neither
    // is entirely inside its own title run and no word marker can fire. The
    // alternative — the bare position rule — is the false-positive class
    // this replaced. The import legs' episode/movie mapping, the
    // largest-file choice, the bytes-per-minute floor and the scan review
    // screen are the nets that catch what gets through here.
    assert!(!is_promo_content_past_title(
        "Show S01E03 Bloopers",
        "Show S01E03 Bloopers"
    ));
    // The same name with a quality tag DOES have a boundary, and fires.
    assert!(is_promo_content_past_title(
        "Show S01E03 1080p WEB Bloopers",
        "Show S01E03"
    ));
}

#[test]
fn a_target_less_check_always_exempts_the_first_token() {
    // An empty or unrecoverable title run must not turn the opening word of
    // a real title into a promo verdict.
    assert!(!is_promo_content_past_title("Trailer Park Boys", ""));
    assert!(!is_promo_content_past_title("Extras", ""));
}

#[test]
fn extra_tokens_flag_the_odyssey_making_of_shape() {
    assert!(title_carries_extra_tokens(
        undated("The Odyssey"),
        undated("The Odyssey The Making Of An Epic")
    ));
}

#[test]
fn extra_tokens_ignore_edition_and_packaging_tails() {
    for (library, release) in [
        (
            "The Lord of the Rings: The Fellowship of the Ring",
            "The Lord of the Rings: The Fellowship of the Ring Extended Edition",
        ),
        ("Blade Runner", "Blade Runner - The Final Cut"),
        ("Dune: Part Two", "Dune Part Two IMAX"),
        ("Aliens", "Aliens (1986) Special Edition"),
    ] {
        assert!(
            !title_carries_extra_tokens(undated(library), undated(release)),
            "{release} must stay acquirable for {library}"
        );
    }
}

#[test]
fn extra_tokens_ignore_a_language_run_between_title_and_year() {
    // Scene groups write the language between the title and the year.
    // The caller passes the pre-year run
    // (`cider_parser::title_of`), so the fixtures are that run rather than
    // the whole release name.
    for (library, release) in [
        ("Amelie", "Amelie TRUEFRENCH"),
        ("Downfall", "Downfall German DL"),
        ("Parasite", "Parasite MULTi VFF"),
        ("The Great Beauty", "The Great Beauty ITA Sub"),
        ("Roma", "Roma VOSTFR"),
    ] {
        assert!(
            !title_carries_extra_tokens(undated(library), undated(release)),
            "{release} must stay acquirable for {library}"
        );
    }
}

#[test]
fn extra_tokens_allow_an_article_or_year_before_the_library_title() {
    // A library row titled `Odyssey` still matches the scene form that spells
    // the article; the prefix-safe set is what keeps the position rule from
    // over-rejecting.
    assert!(!title_carries_extra_tokens(
        dated("Odyssey", 2026),
        dated("The Odyssey", 2026)
    ));
    assert!(!title_carries_extra_tokens(
        dated("Odyssey", 2026),
        dated("2026 The Odyssey", 2026)
    ));
}

#[test]
fn extra_tokens_reject_a_leading_language_tag_by_design() {
    // Intended behaviour, not an oversight: nothing distinguishes a leading
    // `TRUEFRENCH` that is a language tag from a leading word that is part of
    // the title, and admitting the trailing vocabulary in front is exactly
    // what accepted `Greek Wedding` for `Wedding`. Scene names put the
    // language AFTER the title, which is the form the acceptance path serves.
    assert!(title_carries_extra_tokens(
        undated("Amelie"),
        undated("TRUEFRENCH Amelie")
    ));
    assert!(title_carries_extra_tokens(
        undated("Amelie"),
        undated("MULTi Amelie")
    ));
    // The trailing form of the same tag stays accepted.
    assert!(!title_carries_extra_tokens(
        undated("Amelie"),
        undated("Amelie TRUEFRENCH")
    ));
}

#[test]
fn extra_tokens_reject_a_release_that_only_contains_the_library_title() {
    // Position is the whole of the rule. `greek`, `italian` and `the`
    // are all legitimate TRAILING tags, so judging the leading tokens by the
    // ignorable list read every one of these as the same film.
    for (library, release) in [
        ("Wedding", "Greek Wedding"),
        ("Job", "The Italian Job"),
        ("Doll", "Russian Doll"),
        ("The Odyssey", "Inside The Odyssey"),
    ] {
        assert!(
            title_carries_extra_tokens(undated(library), undated(release)),
            "{release} must not be accepted for {library}"
        );
    }
}

#[test]
fn extra_tokens_read_a_corroborated_aka_residual_as_an_alternate_title() {
    assert!(!title_carries_extra_tokens(
        dated("The Wages of Fear", 1953),
        dated("The Wages of Fear AKA Le Salaire de la Peur", 1953)
    ));
    assert!(!title_carries_extra_tokens(
        dated("The Handmaiden", 2016),
        dated("The Handmaiden AKA Ah-ga-ssi", 2016)
    ));
    // ±1 absorbs a release/rerelease disagreement.
    assert!(!title_carries_extra_tokens(
        dated("Nightmare City", 1980),
        dated("Nightmare City a.k.a. Incubo sulla citta contaminata", 1981)
    ));
}

#[test]
fn extra_tokens_reject_an_aka_run_that_names_a_sequel() {
    // The years can agree and the claim still be false: a sequel's own title
    // re-contains the original's, or carries a part/chapter marker.
    assert!(title_carries_extra_tokens(
        dated("The Godfather", 1972),
        dated("The Godfather AKA The Godfather Part II", 1972)
    ));
    assert!(title_carries_extra_tokens(
        dated("Dune", 2021),
        dated("Dune AKA Chapter Two", 2021)
    ));
    assert!(title_carries_extra_tokens(
        dated("Kill Bill", 2003),
        dated("Kill Bill AKA Kill Bill Vol 2", 2003)
    ));
}

#[test]
fn extra_tokens_reject_an_uncorroborated_aka_residual() {
    // `AKA` is a claim the uploader makes and nothing in the words checks it,
    // so a sequel or a different film in the series wears exactly its shape.
    // The year is the independent evidence; with none, the claim fails.
    assert!(title_carries_extra_tokens(
        dated("Alien", 1979),
        undated("Alien AKA Aliens")
    ));
    assert!(title_carries_extra_tokens(
        dated("The Godfather", 1972),
        undated("The Godfather AKA The Godfather Part II")
    ));
    assert!(title_carries_extra_tokens(
        dated("The Godfather", 1972),
        dated("The Godfather AKA The Godfather Part II", 1974)
    ));
    // Leading text before the library title is not the AKA shape at all.
    assert!(title_carries_extra_tokens(
        dated("The Odyssey", 2026),
        dated("Inside The Odyssey AKA The Making", 2026)
    ));
}

#[test]
fn extra_tokens_stay_silent_when_the_library_title_is_absent() {
    // An alternate or localised title shares no contiguous run; the caller
    // cannot tell it from junk, so the predicate must not guess.
    assert!(!title_carries_extra_tokens(
        undated("The Odyssey"),
        undated("Odyssee")
    ));
    assert!(!title_carries_extra_tokens(
        undated("The Odyssey"),
        undated("The Odyssey")
    ));
    // A release title shorter than the library title is never "extra".
    assert!(!title_carries_extra_tokens(
        undated("The Odyssey"),
        undated("Odyssey")
    ));
}

#[test]
fn extra_tokens_see_through_punctuation_and_hyphens() {
    assert!(title_carries_extra_tokens(
        undated("The Odyssey"),
        undated("The.Odyssey.Making-of.An.Epic")
    ));
}

#[test]
fn corpus_shaped_names_of_the_series_name_it() {
    let refused: Vec<String> = CORPUS_SERIES_NAMES
        .iter()
        .filter(|(title, year, name)| !release_names_the_series(series(title, *year), name))
        .map(|(title, year, name)| format!("{title} ({year:?}) <- {name:?}"))
        .collect();
    assert!(
        refused.is_empty(),
        "releases of the series were refused:\n{}",
        refused.join("\n"),
    );
}

#[test]
fn corpus_shaped_names_of_other_shows_do_not_name_the_series() {
    let accepted: Vec<String> = CORPUS_OTHER_SHOW_NAMES
        .iter()
        .filter(|(title, year, name)| release_names_the_series(series(title, *year), name))
        .map(|(title, year, name)| format!("{title} ({year:?}) <- {name:?}"))
        .collect();
    assert!(
        accepted.is_empty(),
        "releases of other shows were accepted:\n{}",
        accepted.join("\n"),
    );
}

#[test]
fn a_release_named_after_the_original_title_names_the_series() {
    let money_heist = TitledSeries {
        title: "Money Heist",
        original_title: Some("La casa de papel"),
        year: Some(2017),
        aliases: &[],
    };
    for (expected, name) in [
        (true, "La Casa de Papel"),
        (true, "Money Heist"),
        // The alias is a whole title too: extending it is another show.
        (false, "La Casa de Papel Corea"),
    ] {
        assert_eq!(
            expected,
            release_names_the_series(money_heist, name),
            "whether {name:?} names Money Heist",
        );
    }
}

#[test]
fn a_year_beside_the_title_must_agree_with_the_first_air_year() {
    for (expected, title, year, name) in [
        // ±1 absorbs a premiere that straddles the new year; beyond it the
        // year names another series of the same title.
        (
            true,
            "Battlestar Galactica",
            Some(2004),
            "Battlestar Galactica 2003",
        ),
        (
            false,
            "Battlestar Galactica",
            Some(2004),
            "Battlestar Galactica 1978",
        ),
        // With no first-air year on record there is nothing to contradict.
        (
            true,
            "Battlestar Galactica",
            None,
            "Battlestar Galactica 1978",
        ),
        // A year the library title carries stands in for a missing one.
        (false, "Doctor Who (2005)", None, "Doctor Who 1963"),
    ] {
        assert_eq!(
            expected,
            release_names_the_series(series(title, year), name),
            "whether {name:?} names {title} ({year:?})",
        );
    }
}

#[test]
fn a_country_the_library_title_carries_pins_the_release() {
    for (expected, title, name) in [
        // Omitting the library's qualifier is fine; contradicting it is not.
        (true, "The Office (US)", "The Office"),
        (false, "The Office (US)", "The Office AU"),
        // A code outside the scene set is still the library's own qualifier.
        (true, "Stromberg (DE)", "Stromberg DE"),
        (true, "Stromberg (DE)", "Stromberg"),
        // A parenthesised tail that is neither a year nor a code is title
        // words.
        (false, "Cosmos (A Spacetime Odyssey)", "Cosmos"),
    ] {
        assert_eq!(
            expected,
            release_names_the_series(series(title, None), name),
            "whether {name:?} names {title}",
        );
    }
}

#[test]
fn a_franchise_before_the_series_title_is_another_show_by_design() {
    // Deliberate, like the movie rule's leading-word refusal: nothing tells
    // `Star Wars Andor` from `The Ghost Town Terror`, where the leading words
    // really do name another show. Only articles may precede the title.
    assert!(
        !release_names_the_series(series("Andor", Some(2022)), "Star Wars Andor"),
        "a franchise prefix names another show",
    );
    assert!(
        release_names_the_series(series("Office", None), "The Office"),
        "an article may precede the title",
    );
}

#[test]
fn a_possessive_split_at_its_apostrophe_folds_back_to_its_word() {
    for (title, name) in [
        ("Grey's Anatomy", "Grey s Anatomy"),
        (
            "Marvel's Agents of S.H.I.E.L.D.",
            "Marvel s Agents of S H I E L D",
        ),
    ] {
        assert!(
            release_names_the_series(series(title, None), name),
            "{name:?} names {title}",
        );
    }
}

#[test]
fn a_title_that_is_itself_a_year_is_matched_as_title_words() {
    assert!(
        release_names_the_series(series("1883", Some(2021)), "1883"),
        "the title 1883 names the series 1883",
    );
    assert!(
        !release_names_the_series(series("1883", Some(2021)), "1923"),
        "another year-shaped title names another series",
    );
}

#[test]
fn a_title_ending_in_a_year_like_word_keeps_it_as_a_title_word() {
    for (expected, name) in [
        (true, "Blade Runner 2099"),
        (true, "Blade Runner 2099 2026"),
        (false, "Blade Runner 2026"),
        (false, "Blade Runner"),
    ] {
        assert_eq!(
            expected,
            release_names_the_series(series("Blade Runner 2099", Some(2026)), name),
            "whether {name:?} names Blade Runner 2099",
        );
    }
}

#[test]
fn an_empty_name_or_an_unfoldable_title_names_nothing() {
    for (title, name) in [
        ("The Terror", ""),
        ("The Terror", " / "),
        ("...", "The Terror"),
    ] {
        assert!(
            !release_names_the_series(series(title, None), name),
            "{name:?} does not name {title:?}",
        );
    }
}

#[test]
fn a_release_named_after_an_alias_names_the_series() {
    let aliases = [alias("Great Greek Myths The Iliad", Some(2019))];
    let myths = aliased("Great Greek Myths", Some(2016), &aliases);
    for (expected, name) in [
        (true, "Great Greek Myths The Iliad 2019"),
        (true, "Great Greek Myths The Iliad"),
        // The alias is a whole title: extending it is another show.
        (false, "Great Greek Myths The Iliad Extended 2019"),
        // A year beside the alias is read against the alias's own year.
        (true, "Great Greek Myths The Iliad 2020"),
        (false, "Great Greek Myths The Iliad 2016"),
        (false, "Great Greek Myths The Iliad 2022"),
        // The display title keeps the first-air year.
        (true, "Great Greek Myths 2015"),
        (false, "Great Greek Myths 2019"),
    ] {
        assert_eq!(
            expected,
            release_names_the_series(myths, name),
            "whether {name:?} names Great Greek Myths with its Iliad alias",
        );
    }
}

#[test]
fn a_yearless_alias_admits_any_year_beside_it() {
    let aliases = [alias("Great Greek Myths The Odyssey", None)];
    let myths = aliased("Great Greek Myths", Some(2016), &aliases);
    for (expected, name) in [
        (true, "Great Greek Myths The Odyssey 2020"),
        (true, "Great Greek Myths The Odyssey 1990"),
        (true, "Great Greek Myths The Odyssey"),
        (false, "Great Greek Myths 2019"),
    ] {
        assert_eq!(
            expected,
            release_names_the_series(myths, name),
            "whether {name:?} names Great Greek Myths with a yearless Odyssey alias",
        );
    }
}

#[test]
fn a_series_is_named_in_the_year_of_the_title_naming_the_release() {
    let aliases = [
        alias("Great Greek Myths The Iliad", Some(2019)),
        alias("Great Greek Myths The Odyssey", None),
    ];
    let myths = aliased("Great Greek Myths", Some(2016), &aliases);
    for (expected, name, year) in [
        (true, "Great Greek Myths 2016", 2016),
        (true, "Great Greek Myths The Iliad 2019", 2019),
        // The display title's year is not the alias's, nor the other way round.
        (false, "Great Greek Myths The Iliad 2016", 2016),
        (false, "Great Greek Myths 2019", 2019),
        // Within ±1 the title names the release, but not in exactly that year.
        (false, "Great Greek Myths The Iliad 2020", 2020),
        // A yearless alias carries no year to be named in.
        (false, "Great Greek Myths The Odyssey 2020", 2020),
    ] {
        assert_eq!(
            expected,
            myths.is_named_in_year(name, year),
            "whether Great Greek Myths is named in {year} by {name:?}",
        );
    }
}

#[test]
fn a_series_without_a_first_air_year_is_named_in_the_year_its_title_carries() {
    let undated = series("Doctor Who (2005)", None);
    let dated = series("Doctor Who", Some(2005));
    for (series, label) in [(undated, "Doctor Who (2005)"), (dated, "Doctor Who 2005")] {
        for (expected, name, year) in [
            (true, "Doctor Who 2005", 2005),
            // Within ±1 the title names the release, but not in exactly that year.
            (false, "Doctor Who 2006", 2006),
        ] {
            assert_eq!(
                expected,
                series.is_named_in_year(name, year),
                "whether {label} is named in {year} by {name:?}",
            );
        }
    }
}

#[test]
fn an_alias_keeps_its_title_trimmed_and_collapsed() {
    let alias = alias("  Great  Greek\tMyths   The Iliad ", Some(2019));
    assert_eq!(
        ("Great Greek Myths The Iliad", Some(2019)),
        (alias.title(), alias.year()),
        "an alias stores its title with its whitespace trimmed and collapsed, and its year",
    );
}

#[test]
fn an_alias_refuses_a_title_with_no_word() {
    for title in ["", "   ", "...", " - / "] {
        assert_eq!(
            Err(SeriesAliasError::Empty),
            SeriesAlias::new(title, None),
            "{title:?} holds no word",
        );
    }
}

#[test]
fn an_alias_refuses_a_title_past_512_bytes() {
    assert_eq!(
        (Err(SeriesAliasError::TooLong), true),
        (
            SeriesAlias::new(&"x".repeat(513), None),
            SeriesAlias::new(&"x".repeat(512), None).is_ok(),
        ),
        "an alias of 513 bytes is refused and one of 512 is kept",
    );
}

#[test]
fn an_alias_refuses_a_parenthesised_year_or_country() {
    for title in [
        "Great Greek Myths (2019)",
        "The Office (US)",
        "Stromberg (de)",
    ] {
        assert_eq!(
            Err(SeriesAliasError::CarriesQualifier),
            SeriesAlias::new(title, None),
            "{title:?} carries its qualifier in parentheses",
        );
    }
    assert!(
        SeriesAlias::new("Cosmos (A Spacetime Odyssey)", None).is_ok(),
        "a parenthesised tail that is neither a year nor a country is title words",
    );
}

#[test]
fn an_alias_refuses_a_year_that_is_not_four_digits() {
    for year in [0, 999, 10_000] {
        assert_eq!(
            Err(SeriesAliasError::BadYear(year)),
            SeriesAlias::new("Great Greek Myths The Iliad", Some(year)),
            "{year} is not a four-digit year",
        );
    }
    for year in [1000, 9999] {
        assert!(
            SeriesAlias::new("Great Greek Myths The Iliad", Some(year)).is_ok(),
            "{year} is a four-digit year",
        );
    }
}

#[test]
fn a_title_key_drops_articles_qualifiers_dots_and_case() {
    assert_eq!(
        (
            SeriesTitleKey::of("Iliad"),
            SeriesTitleKey::of("SHIELD"),
            SeriesTitleKey::of("doctor who"),
        ),
        (
            SeriesTitleKey::of("The Iliad"),
            SeriesTitleKey::of("S.H.I.E.L.D."),
            SeriesTitleKey::of("Doctor Who (2005)"),
        ),
        "a leading article, the dots of an acronym, a parenthesised year and case do not \
             change a key",
    );
    assert_ne!(
        SeriesTitleKey::of("The Iliad"),
        SeriesTitleKey::of("The Odyssey"),
        "two titles of different words have different keys",
    );
}

#[test]
fn an_alias_collides_with_a_series_a_name_of_either_could_name() {
    let iliad_elsewhere = [alias("Great Greek Myths The Iliad", Some(2016))];
    for (expected, alias, other, case) in [
        (
            true,
            alias("The Office US", None),
            series("The Office (US)", None),
            "the alias read as a release names the other series",
        ),
        (
            true,
            alias("Doctor Who 2005", None),
            series("Doctor Who", Some(2005)),
            "a year in the alias's words is a qualifier of the other title",
        ),
        (
            true,
            alias("Doctor Who", Some(1963)),
            series("Doctor Who (2005)", None),
            "the other title read as a release names the alias, years ignored",
        ),
        (
            true,
            alias("Great Greek Myths The Iliad", Some(2019)),
            aliased("Myths", None, &iliad_elsewhere),
            "the other series holds the same alias with another year",
        ),
        (
            false,
            alias("The Office UK", None),
            series("The Office (US)", None),
            "the other title's country pins another show",
        ),
        (
            false,
            alias("Great Greek Myths The Iliad", Some(2019)),
            series("Great Greek Myths", Some(2016)),
            "the alias extends the other title by words",
        ),
    ] {
        assert_eq!(expected, alias.collides_with(other), "{case}");
    }
}

#[cfg(feature = "serde")]
#[test]
fn a_deserialised_alias_passes_the_constructor() {
    let kept: SeriesAlias = serde_json::from_str(r#"{"title":" The  Iliad ","year":2019}"#)
        .expect("a valid alias deserialises");
    assert_eq!(
        (
            alias("The Iliad", Some(2019)),
            true,
            Some(r#"{"title":"The Iliad","year":2019}"#.to_owned()),
        ),
        (
            kept.clone(),
            serde_json::from_str::<SeriesAlias>(r#"{"title":"The Iliad (2019)","year":null}"#)
                .is_err(),
            serde_json::to_string(&kept).ok(),
        ),
        "deserialising runs the constructor, and an alias serialises as its title and year",
    );
}

#[test]
fn names_of_the_album_name_it() {
    let refused: Vec<String> = ALBUM_RELEASE_NAMES
        .iter()
        .filter(|(artist, title, name)| !release_names_the_album(album(artist, title), name))
        .map(|(artist, title, name)| format!("{artist} - {title} <- {name:?}"))
        .collect();
    assert!(
        refused.is_empty(),
        "releases of the album were refused:\n{}",
        refused.join("\n"),
    );
}

#[test]
fn names_of_another_album_do_not_name_it() {
    let accepted: Vec<String> = OTHER_ALBUM_RELEASE_NAMES
        .iter()
        .filter(|(artist, title, name)| release_names_the_album(album(artist, title), name))
        .map(|(artist, title, name)| format!("{artist} - {title} <- {name:?}"))
        .collect();
    assert!(
        accepted.is_empty(),
        "releases of another album were accepted:\n{}",
        accepted.join("\n"),
    );
}

#[test]
fn a_release_name_without_the_album_accents_names_it() {
    let refused: Vec<&str> = [
        (
            "M\u{1ed9}ng Tuy\u{1ebf}t",
            "Artist - Mong Tuyet (2001) [FLAC]",
        ),
        ("\u{1e2}lfred", "Artist - Aelfred (2001) [FLAC]"),
        // The Catalan middle dot joins its letters, written apart or inside `ŀ`.
        ("Co\u{140}lecci\u{f3}", "Artist - Colleccio (2001) [FLAC]"),
        ("Col\u{b7}lecci\u{f3}", "Artist - Colleccio (2001) [FLAC]"),
    ]
    .into_iter()
    .filter(|&(title, name)| !release_names_the_album(album("Artist", title), name))
    .map(|(title, _)| title)
    .collect();
    assert!(refused.is_empty(), "refused for {refused:?}");
}

#[test]
fn a_lone_word_after_the_title_is_refused_even_as_a_scene_group() {
    // Deliberate: a word glued on after the title reads exactly like an album
    // word, so `Pink_Floyd-Animals-GROUP` is refused for the same reason
    // `Led_Zeppelin-Led_Zeppelin-II` must be. A group is a group only behind a
    // qualifier (`…-2011-GROUP`).
    for (artist, title, name) in [
        (
            "Led Zeppelin",
            "Led Zeppelin",
            "Led_Zeppelin-Led_Zeppelin-II",
        ),
        ("Pink Floyd", "Animals", "Pink_Floyd-Animals-GROUP"),
    ] {
        assert!(
            !release_names_the_album(album(artist, title), name),
            "{name:?} is refused for {title}",
        );
    }
    assert!(
        release_names_the_album(
            album("Pink Floyd", "Animals"),
            "Pink_Floyd-Animals-2011-GROUP"
        ),
        "a group behind a qualifier is a scene group",
    );
}

#[test]
fn a_collaboration_credit_before_the_artist_is_refused_by_design() {
    // Like the series rule's franchise prefix: nothing tells `Lou Reed &
    // Metallica` from `Queen Latifah`, where the extra words really do name
    // another artist.
    assert!(
        !release_names_the_album(
            album("Metallica", "Lulu"),
            "Lou Reed & Metallica - Lulu (2011) [FLAC]"
        ),
        "a name opening with another credit is refused",
    );
}

#[test]
fn a_bracket_is_a_qualifier_unless_it_names_another_release() {
    for (expected, name) in [
        (
            true,
            "Led Zeppelin - Led Zeppelin [Remastered] (Deluxe Edition) {2014}",
        ),
        (true, "Led Zeppelin - Led Zeppelin (1969"),
        (true, "Led Zeppelin - Led Zeppelin (2018 Remix) [FLAC]"),
        (false, "Led Zeppelin - Led Zeppelin (Live At The Olympia)"),
        (false, "Led Zeppelin - Led Zeppelin Live At The Olympia"),
    ] {
        assert_eq!(
            expected,
            release_names_the_album(album("Led Zeppelin", "Led Zeppelin"), name),
            "whether {name:?} names Led Zeppelin",
        );
    }
}

#[test]
fn an_other_release_word_the_library_title_owns_does_not_refuse_the_album() {
    // A live album whose title carries the word is still its own release;
    // the same bracket on another album is a live recording of it.
    assert!(
        release_names_the_album(
            album("George Harrison", "The Concert for Bangladesh (Live)"),
            "George Harrison - The Concert for Bangladesh (Live) [FLAC]"
        ),
        "the title owns `live`",
    );
    assert!(
        !release_names_the_album(
            album("George Harrison", "All Things Must Pass"),
            "George Harrison - All Things Must Pass (Live) [FLAC]"
        ),
        "a bracketed `live` the title does not own is another recording",
    );
}

#[test]
fn a_leading_genre_bracket_never_refuses_the_album() {
    // RuTracker opens a name with the genre, before the artist; `Instrumental`
    // there says what the music is, not which recording this is.
    for (artist, title, name) in [
        (
            "Joe Satriani",
            "Surfing with the Alien",
            "(Instrumental Rock) Joe Satriani - Surfing with the Alien - 1987, FLAC (tracks+.cue), lossless",
        ),
        (
            "Explosions in the Sky",
            "The Earth Is Not a Cold Dead Place",
            "(Post-Rock, Instrumental) Explosions in the Sky - The Earth Is Not a Cold Dead Place - 2003, FLAC (image+.cue)",
        ),
    ] {
        assert!(
            release_names_the_album(album(artist, title), name),
            "{name:?} names {title}",
        );
    }
    assert!(
        release_names_the_album(
            album("Pink Floyd", "Animals"),
            "(Live) Pink Floyd - Animals [FLAC]"
        ),
        "a bracket before the artist is read as a genre, whatever it says",
    );
}

#[test]
fn an_edition_bracket_and_the_brackets_after_it_never_refuse_the_album() {
    for (artist, title, name) in [
        (
            "Nirvana",
            "Nevermind",
            "Nirvana - Nevermind (20th Anniversary Super Deluxe Edition, incl. Live at the Paramount) [FLAC]",
        ),
        (
            "Pink Floyd",
            "The Dark Side of the Moon",
            "Pink Floyd - The Dark Side of the Moon (Immersion Box Set, Demos & Live) [FLAC]",
        ),
        (
            "The Beatles",
            "Let It Be",
            "The Beatles - Let It Be (Super Deluxe) (Sessions) [FLAC]",
        ),
        (
            "Pink Floyd",
            "Animals",
            "Pink Floyd - Animals (Remastered) (Live) [FLAC]",
        ),
    ] {
        assert!(
            release_names_the_album(album(artist, title), name),
            "{name:?} names {title}",
        );
    }
    assert!(
        !release_names_the_album(
            album("Led Zeppelin", "Led Zeppelin"),
            "Led Zeppelin - Led Zeppelin (Live At The Olympia) (Remastered) [FLAC]"
        ),
        "an edition bracket after an other-release bracket does not excuse it",
    );
}

#[test]
fn a_live_album_owns_the_words_naming_a_live_recording() {
    // Neither title spells `live`: *Unplugged* and *Alive!* say it themselves,
    // and a MusicBrainz Live release type says it for any title.
    for (artist, title, name) in [
        (
            "Eric Clapton",
            "Unplugged",
            "Eric Clapton - Unplugged (Live) [FLAC]",
        ),
        ("KISS", "Alive!", "KISS - Alive! (Live) [FLAC]"),
    ] {
        assert!(
            release_names_the_album(album(artist, title), name),
            "{name:?} names {title}",
        );
    }
    let made_in_japan = "Deep Purple - Made in Japan (Live) [FLAC]";
    assert!(
        release_names_the_album(live_album("Deep Purple", "Made in Japan"), made_in_japan),
        "a live album's release calls itself live",
    );
    assert!(
        !release_names_the_album(album("Deep Purple", "Made in Japan"), made_in_japan),
        "a studio album's live recording is another release",
    );
}

#[test]
fn a_live_album_still_refuses_every_other_kind_of_release() {
    for name in [
        "Eric Clapton - Unplugged (Tribute) [FLAC]",
        "Eric Clapton - Unplugged (Karaoke) [FLAC]",
        "Eric Clapton - Unplugged (Demos) [FLAC]",
    ] {
        assert!(
            !release_names_the_album(album("Eric Clapton", "Unplugged"), name),
            "{name:?} is another release of Unplugged",
        );
    }
}

#[test]
fn a_studio_album_refuses_a_live_tribute_or_karaoke_release() {
    for name in [
        "Led Zeppelin - Led Zeppelin (Live At The Olympia) [FLAC]",
        "Led_Zeppelin-Led_Zeppelin-2014-FLAC-Live",
        "Led Zeppelin - Led Zeppelin (Tribute) [FLAC]",
        "Led Zeppelin - Led Zeppelin (Karaoke) [FLAC]",
    ] {
        assert!(
            !release_names_the_album(album("Led Zeppelin", "Led Zeppelin"), name),
            "{name:?} is another release of Led Zeppelin",
        );
    }
}

#[test]
fn a_bare_rate_number_counts_only_beside_a_format_or_rate() {
    for (expected, name) in [
        (true, "Pink Floyd - Animals (1977) FLAC 24 96"),
        (true, "Pink Floyd - Animals 1977 24bit 96"),
        (true, "Pink Floyd - Animals FLAC 44.1"),
        (false, "Pink Floyd - Animals 1977 24"),
        (false, "Pink Floyd - Animals 24 96 FLAC"),
    ] {
        assert_eq!(
            expected,
            release_names_the_album(album("Pink Floyd", "Animals"), name),
            "whether {name:?} names Animals",
        );
    }
}

#[test]
fn a_hyphenated_rate_pair_ending_the_name_is_a_rate_not_a_scene_group() {
    for (expected, name) in [
        (true, "Pink Floyd - Animals (1977) 24-96"),
        (true, "Pink Floyd - Animals 1977 Vinyl Rip 24-96"),
        (true, "Pink Floyd - Animals (1977) [FLAC 24-96]"),
        // `(2018 Remix)` is a qualifier only as a bracket dropped whole, and
        // that leaves the bare `24` straight after the title, where it
        // numbers an album; read as words, `remix` is not a copy qualifier.
        (false, "Pink Floyd - Animals (2018 Remix) 24-96"),
    ] {
        assert_eq!(
            expected,
            release_names_the_album(album("Pink Floyd", "Animals"), name),
            "whether {name:?} names Animals",
        );
    }
}

#[test]
fn a_name_past_the_length_cap_names_nothing() {
    let prefix = "Pink Floyd - Animals";
    let padding = " flac".repeat((MAX_RELEASE_NAME_BYTES - prefix.len()) / " flac".len());
    let at_cap = format!("{prefix}{padding}");
    let at_cap = format!(
        "{at_cap}{}",
        " ".repeat(MAX_RELEASE_NAME_BYTES - at_cap.len())
    );
    let past_cap = format!("{at_cap} ");
    let animals = album("Pink Floyd", "Animals");
    assert_eq!(
        (true, false),
        (
            release_names_the_album(animals, &at_cap),
            release_names_the_album(animals, &past_cap)
        ),
        "a name at the cap is read; one byte past it names nothing",
    );
}

#[test]
fn a_short_name_whose_fold_passes_the_length_cap_names_nothing() {
    // U+FDFA is 3 bytes and folds to 33: a name of 323 bytes folds to 3323, one of 623 to 6623.
    let animals = album("Pink Floyd", "Animals");
    let name = |marks: usize| format!("Pink Floyd - Animals [{}]", "\u{fdfa}".repeat(marks));
    assert_eq!(
        (true, false),
        (
            release_names_the_album(animals, &name(100)),
            release_names_the_album(animals, &name(200))
        ),
        "a name folding under the cap is read; one folding past it names nothing",
    );
}

#[test]
fn an_empty_name_or_an_unfoldable_artist_or_title_names_nothing() {
    for (artist, title, name) in [
        ("Pink Floyd", "Animals", ""),
        ("Pink Floyd", "Animals", "[FLAC] (1977)"),
        ("...", "Animals", "Pink Floyd - Animals"),
        ("Pink Floyd", "...", "Pink Floyd - Animals"),
    ] {
        assert!(
            !release_names_the_album(album(artist, title), name),
            "{name:?} does not name {artist:?} - {title:?}",
        );
    }
}

#[test]
fn series_years_agree_within_one_year_or_when_either_is_unknown() {
    for (expected, series_year, written_year) in [
        (true, Some(2005), Some(2005)),
        (true, Some(2005), Some(2006)),
        (true, Some(2005), Some(2004)),
        (false, Some(2005), Some(2007)),
        (false, Some(2005), Some(1963)),
        (true, None, Some(1963)),
        (true, Some(2005), None),
    ] {
        assert_eq!(
            expected,
            series_years_agree(series_year, written_year),
            "whether {written_year:?} agrees with {series_year:?}",
        );
    }
}

#[test]
fn normalize_file_name_strips_extension_and_track_prefix() {
    for (file_name, expected) in [
        ("01_-_Hello_World.flac", "hello world"),
        ("02. Goodbye (Blue) Sky.flac", "goodbye blue sky"),
        ("Song", "song"),
    ] {
        assert_eq!(
            expected,
            normalize_file_name(file_name),
            "{file_name:?} reads without its extension and track number",
        );
    }
}

#[test]
fn normalize_keeps_a_title_leading_number_and_dotted_number() {
    for (title, expected) in [
        ("7 Days", "7 days"),
        ("20syl", "20syl"),
        ("Modeselektion Vol.03", "modeselektion vol 03"),
        ("Dr.Dre", "dr dre"),
        ("Type.Raw", "type raw"),
        ("99.9%", "99 9"),
    ] {
        assert_eq!(expected, normalize(title), "{title:?} reads as a title");
    }
}

#[test]
fn normalize_keeps_a_pure_numeric_title() {
    // A numeric title must survive normalisation rather than be stripped to
    // empty (the track-prefix stripper must leave an all-digit input alone).
    for fold in [normalize, normalize_file_name] {
        assert_eq!("1979", fold("1979"), "an all-digit title keeps its digits");
    }
}

#[test]
fn normalize_caps_an_oversized_input() {
    let huge = format!("{}.flac", "a".repeat(20_000));
    for fold in [normalize, normalize_file_name] {
        assert!(
            fold(&huge).len() <= 512,
            "an oversized input is cut to at most 512 bytes",
        );
    }
}

#[test]
fn a_name_capped_inside_a_character_cuts_before_it() {
    // Byte 512 falls inside the 256th two-byte `é`, so the cut keeps 255 of them.
    let name = format!("a{}", "é".repeat(300));
    assert_eq!(
        format!("a{}", "é".repeat(255)),
        normalize(&name),
        "the cap steps back to the character boundary below it",
    );
}

#[test]
fn normalize_elides_an_apostrophe_instead_of_splitting_its_word() {
    // A scene file name drops the apostrophe a track title carries, so both
    // sides must read the same words: `dont`, never `don t`.
    assert_eq!(
        "queen dont stop me now",
        normalize_file_name("12-queen-dont_stop_me_now.flac"),
        "the scene file name folds to its words",
    );
    for title in [
        "Don't Stop Me Now",
        "Don\u{2019}t Stop Me Now",
        "Don\u{2018}t Stop Me Now",
        "Don\u{02BC}t Stop Me Now",
        "Don`t Stop Me Now",
    ] {
        assert_eq!(
            "dont stop me now",
            normalize(title),
            "the apostrophe in {title:?} is elided",
        );
    }
    assert_eq!(
        "rock n roll",
        normalize("Rock 'n' Roll"),
        "apostrophes around a word elide without joining it to its neighbours",
    );
}

#[test]
fn jaro_winkler_scores_identical_strings_one() {
    assert!((jaro_winkler("fight club", "fight club") - 1.0).abs() < f64::EPSILON);
}

#[test]
fn jaro_winkler_scores_disjoint_strings_below_confidence() {
    assert!(jaro_winkler("ok computer", "kid a") < 0.92);
}

#[test]
fn clean_title_folds_a_library_title_to_its_scene_form() {
    assert_eq!(
        "Star Trek Strange New Worlds",
        clean_title("Star Trek: Strange New Worlds"),
    );
    assert_eq!("Sex Love and Goop", clean_title("Sex, Love & Goop"));
    assert_eq!(
        "Marvels Jessica Jones",
        clean_title("Marvel's Jessica Jones")
    );
    assert_eq!(
        "Whose Line Is It Anyway US",
        clean_title("Whose Line Is It Anyway (US)")
    );
}

#[test]
fn clean_title_leaves_an_already_clean_title_byte_identical() {
    // The search side builds its indexer query through this fold, so a title
    // that is already scene-shaped must survive it unchanged — including the
    // ASCII hyphen and the digits a `9-1-1` style title depends on.
    assert_eq!("Breaking Bad", clean_title("Breaking Bad"));
    assert_eq!("X-Men 97", clean_title("X-Men 97"));
    assert_eq!("9-1-1 Lone Star", clean_title("9-1-1 Lone Star"));
}

#[test]
fn clean_title_is_idempotent() {
    // The import side folds a title recovered from a scene name (already
    // punctuation-free) and compares it to the folded library title, so a
    // second application must be a no-op or the two sides drift again.
    for raw in [
        "Star Trek: Strange New Worlds",
        "Sex, Love & Goop",
        "X-Men '97",
        "Marvel\u{2019}s Agents",
    ] {
        let once = clean_title(raw);
        assert_eq!(once, clean_title(&once), "fold is idempotent for {raw}");
    }
}

#[test]
fn clean_title_separates_a_scene_underscore() {
    assert_eq!("The Northman", clean_title("The_Northman"));
}

#[test]
fn clean_title_elides_a_leading_and_a_curly_apostrophe() {
    assert_eq!("X-Men 97", clean_title("X-Men '97"));
    assert_eq!("Marvels", clean_title("Marvel\u{2019}s"));
}

#[test]
fn clean_title_folds_a_unicode_dash_to_an_ascii_hyphen() {
    assert_eq!("X-Men 97", clean_title("X\u{2013}Men '97"));
    assert_eq!("Spider-Man", clean_title("Spider\u{2014}Man"));
}

#[test]
fn clean_title_collapses_and_trims_whitespace() {
    assert_eq!("X-Men 97", clean_title("  X-Men    97  "));
}
