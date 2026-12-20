// allow-reason: tests assert on the parsed variant; a wrong variant should crash the test loudly.
#![allow(clippy::panic)]

use cider_core::MediaType;
use cider_parser::{
    EpisodeNumbers, LibraryName, is_part_folder, library_episode, parse_library_name,
};

#[test]
fn movie_recovers_title_and_year() {
    let got = parse_library_name(
        &["Movie (2019)", "Movie (2019) Bluray-1080p.mkv"],
        MediaType::Movies,
    );
    assert_eq!(
        Some(LibraryName::Movie {
            title: "Movie".to_owned(),
            year: Some(2019),
        }),
        got,
    );
}

#[test]
fn episode_recovers_required_series_season_and_episode() {
    match parse_library_name(
        &["Show (2019)", "Season 01", "S01E01 - Title.mkv"],
        MediaType::Tv,
    ) {
        Some(LibraryName::Episode {
            series_title,
            season,
            episode,
            ..
        }) => assert_eq!(
            ("Show".to_owned(), 1_u16, 1_u16),
            (series_title, season, episode)
        ),
        other => panic!("expected Episode, got {other:?}"),
    }
}

#[test]
fn track_recovers_required_artist_and_album() {
    match parse_library_name(
        &["Artist", "Album (2020)", "01 - Track.flac"],
        MediaType::Music,
    ) {
        Some(LibraryName::Track { artist, album, .. }) => {
            assert_eq!(("Artist".to_owned(), "Album".to_owned()), (artist, album));
        }
        other => panic!("expected Track, got {other:?}"),
    }
}

#[test]
fn movie_year_in_title_prefers_parenthetical_year() {
    match parse_library_name(
        &[
            "2001 A Space Odyssey (1968)",
            "2001 A Space Odyssey (1968) Bluray-1080p.mkv",
        ],
        MediaType::Movies,
    ) {
        Some(LibraryName::Movie { year, .. }) => assert_eq!(Some(1968), year),
        other => panic!("expected Movie, got {other:?}"),
    }
}

#[test]
fn episode_specials_folder_yields_season_zero() {
    match parse_library_name(
        &["Show (2019)", "Specials", "S00E01 - Pilot Promo.mkv"],
        MediaType::Tv,
    ) {
        Some(LibraryName::Episode {
            season, episode, ..
        }) => {
            assert_eq!((0_u16, 1_u16), (season, episode));
        }
        other => panic!("expected Episode, got {other:?}"),
    }
}

#[test]
fn episode_multi_digit_season_and_episode() {
    match parse_library_name(
        &["Show (2019)", "Season 12", "S12E34 - Title.mkv"],
        MediaType::Tv,
    ) {
        Some(LibraryName::Episode {
            season, episode, ..
        }) => {
            assert_eq!((12_u16, 34_u16), (season, episode));
        }
        other => panic!("expected Episode, got {other:?}"),
    }
}

#[test]
fn track_without_year_has_none_album_year() {
    match parse_library_name(&["Artist", "Album", "01 - Track.flac"], MediaType::Music) {
        Some(LibraryName::Track { album_year, .. }) => assert_eq!(None, album_year),
        other => panic!("expected Track, got {other:?}"),
    }
}

#[test]
fn track_without_track_number_has_none_track_number() {
    match parse_library_name(&["Artist", "Album (2020)", "Track.flac"], MediaType::Music) {
        Some(LibraryName::Track { track_number, .. }) => assert_eq!(None, track_number),
        other => panic!("expected Track, got {other:?}"),
    }
}

#[test]
fn empty_segments_is_none() {
    assert_eq!(None, parse_library_name(&[], MediaType::Movies));
}

#[test]
fn movie_without_recoverable_title_is_none() {
    assert_eq!(
        None,
        parse_library_name(
            &["1080p BluRay x264", "1080p BluRay x264.mkv"],
            MediaType::Movies,
        ),
    );
}

#[test]
fn episode_without_marker_is_none() {
    assert_eq!(
        None,
        parse_library_name(
            &["Show (2019)", "Extras", "Behind The Scenes.mkv"],
            MediaType::Tv,
        ),
    );
}

#[test]
fn episode_without_series_title_is_none() {
    assert_eq!(
        None,
        parse_library_name(&["S01E01 - Title.mkv"], MediaType::Tv),
    );
}

#[test]
fn track_without_album_is_none() {
    assert_eq!(
        None,
        parse_library_name(&["Artist", "Track.flac"], MediaType::Music),
    );
}

#[test]
fn track_leading_bracketed_year_is_the_album_year() {
    for (folder, album, year) in [
        ("[2014] Inner Peace EP", "Inner Peace EP", 2014),
        ("(1999) Album", "Album", 1999),
        ("[2014] - Album", "Album", 2014),
    ] {
        assert_eq!(
            Some(track("CloZee", album, Some(year))),
            track_in("CloZee", folder),
            "{folder:?} reads as {album:?} of {year}",
        );
    }
}

#[test]
fn track_leading_year_before_a_separator_is_the_album_year() {
    for folder in ["2016 - Prankster Bride", "2016 \u{2013} Prankster Bride"] {
        assert_eq!(
            Some(track("De-Phazz", "Prankster Bride", Some(2016))),
            track_in("De-Phazz", folder),
            "{folder:?} reads as Prankster Bride of 2016",
        );
    }
}

#[test]
fn track_braced_year_is_the_album_year() {
    assert_eq!(
        Some(track("Nine Inch Nails", "Ghosts I\u{2013}IV", Some(2008))),
        track_in("Nine Inch Nails", "Ghosts I\u{2013}IV ({2008})"),
        "a braced year is the album year",
    );
}

#[test]
fn track_album_folder_repeating_its_artist_names_the_album_alone() {
    for (artist, folder, album, year) in [
        (
            "Mister T",
            "2013 - Mister T. - Play It Loud Remixes",
            "Play It Loud Remixes",
            Some(2013),
        ),
        (
            "CloZee",
            "[2014] CloZee - Inner Peace EP",
            "Inner Peace EP",
            Some(2014),
        ),
        (
            "Poldoore",
            "Poldoore - 2022 - Soft Focus",
            "Soft Focus",
            Some(2022),
        ),
        (
            "Modeselektor",
            "Modeselektor - Modeselektion Vol.03",
            "Modeselektion Vol 03",
            None,
        ),
        (
            "AllttA",
            "Alltta - Choo Choo (Alligatorz Remix)",
            "Choo Choo (Alligatorz Remix)",
            None,
        ),
    ] {
        assert_eq!(
            Some(track(artist, album, year)),
            track_in(artist, folder),
            "{folder:?} under {artist:?} reads as {album:?}",
        );
    }
}

#[test]
fn track_trailing_format_tags_leave_the_album() {
    for (artist, folder, album, year) in [
        (
            "Trentem\u{f8}ller",
            "2018 - Harbour Boat Trips Vol. 02 Copenhagen [LP 24-192]",
            "Harbour Boat Trips Vol 02 Copenhagen",
            Some(2018),
        ),
        (
            "Trentem\u{f8}ller",
            "2022 - Memoria [2LP 24-192]",
            "Memoria",
            Some(2022),
        ),
        (
            "The Cinematic Orchestra",
            "Every Day [HD]",
            "Every Day",
            None,
        ),
        ("Session Victim", "Needledrop (flac)", "Needledrop", None),
        (
            "Poldoore",
            "Poldoore - 2022 - Soft Focus [FLAC]",
            "Soft Focus",
            Some(2022),
        ),
        (
            "AllttA",
            "AllttA - The Upper Hand [FLAC - 24Bit - 44.1kHz]",
            "The Upper Hand",
            None,
        ),
        (
            "Kognitif",
            "Monometric [WEB Flac] {WEB}",
            "Monometric",
            None,
        ),
        (
            "AllttA",
            "Facing Giants [24bit Hi-Res]",
            "Facing Giants",
            None,
        ),
        (
            "Mister T",
            "Synchronized Roots [24-44,1]",
            "Synchronized Roots",
            None,
        ),
        ("Artist", "Album [320]", "Album", None),
    ] {
        assert_eq!(
            Some(track(artist, album, year)),
            track_in(artist, folder),
            "{folder:?} reads as {album:?}",
        );
    }
}

#[test]
fn track_marked_album_folder_reads_its_title_and_year() {
    for (folder, year) in [
        ("Feel It Out (2003) [Single]", 2003),
        ("Feel It Out (2002) [EP]", 2002),
        ("Feel It Out (2009) [Album 5d2c9e1a]", 2009),
        ("Feel It Out (2003) [Single 2003abcd]", 2003),
    ] {
        assert_eq!(
            Some(track("Phuturistix", "Feel It Out", Some(year))),
            track_in("Phuturistix", folder),
            "{folder:?} reads as Feel It Out of {year}",
        );
    }
}

#[test]
fn track_numeric_album_title_is_not_a_leading_year() {
    for (folder, album, year) in [
        ("1999", "1999", None),
        ("1989 (2014)", "1989", Some(2014)),
        ("2001 A Space Odyssey", "2001 A Space Odyssey", None),
        ("2016 Prankster Bride", "2016 Prankster Bride", None),
        ("1234 - Album", "1234 - Album", None),
        ("[2014]", "[2014]", None),
    ] {
        assert_eq!(
            Some(track("Artist", album, year)),
            track_in("Artist", folder),
            "{folder:?} keeps its number in the album",
        );
    }
}

#[test]
fn track_album_naming_the_artist_and_collaborators_drops_the_prefix() {
    for (artist, folder, album, year) in [
        (
            "Moderator",
            "2022 - Moderator & Drips Zacheer - Pale Blue EP",
            "Pale Blue EP",
            Some(2022),
        ),
        (
            "Moderator",
            "2022 - Moderator & Etherealplcs - Daytrip EP",
            "Daytrip EP",
            Some(2022),
        ),
        (
            "Moderator",
            "2023 - Moderator x Mononome x Drips Zacheer - Anassa",
            "Anassa",
            Some(2023),
        ),
        (
            "Moderator",
            "Moderator AND Oddly Humes - Forbidden Acts Of Vaudeville",
            "Forbidden Acts Of Vaudeville",
            None,
        ),
        (
            "Moderator",
            "Moderator Feat. Billa Qause - Anassa",
            "Anassa",
            None,
        ),
        (
            "Drips Zacheer",
            "Drips Zacheer X Moderator - Pale Blue EP",
            "Pale Blue EP",
            None,
        ),
        (
            "Moderator",
            "Moderators - Album",
            "Moderators - Album",
            None,
        ),
        ("Artist", "Artist", "Artist", None),
    ] {
        assert_eq!(
            Some(track(artist, album, year)),
            track_in(artist, folder),
            "{folder:?} under {artist:?} reads as {album:?}",
        );
    }
}

#[test]
fn a_prefix_joined_by_commas_or_led_by_another_artist_stays() {
    for (folder, album, year) in [
        (
            "2022 - Moderator, Rateone, Spectateur, Linkrust - Lounge Disorder - Singles EP 1-4",
            "Moderator, Rateone, Spectateur, Linkrust - Lounge Disorder - Singles EP 1-4",
            Some(2022),
        ),
        (
            "Drips Zacheer & Moderator - X",
            "Drips Zacheer & Moderator - X",
            None,
        ),
        ("Moderator and - Album", "Moderator and - Album", None),
        (
            "Moderator vs Drips Zacheer - Album",
            "Moderator vs Drips Zacheer - Album",
            None,
        ),
        (
            "Moderator & Drips Zacheer - 2022",
            "Moderator & Drips Zacheer - 2022",
            None,
        ),
    ] {
        assert_eq!(
            Some(track("Moderator", album, year)),
            track_in("Moderator", folder),
            "{folder:?} keeps its prefix",
        );
    }
}

#[test]
fn a_spaced_folder_with_a_double_dash_reads_as_written() {
    assert_eq!(
        Some(track("Artist", "Live--At The Roundhouse-2019", None)),
        track_in("Artist", "Live--At The Roundhouse-2019"),
        "a folder with a space is no scene name",
    );
}

#[test]
fn a_scene_folder_without_a_year_reads_as_written() {
    assert_eq!(
        Some(track("Artist", "Artist--Album-WEB-GRP", None)),
        track_in("Artist", "Artist--Album-WEB-GRP"),
        "a scene name with no year segment is read as any album folder",
    );
}

#[test]
fn track_format_word_outside_a_trailing_tag_stays_in_the_album() {
    for (folder, album, year) in [
        ("LP (2021)", "LP", Some(2021)),
        ("Gradient LP (2025)", "Gradient LP", Some(2025)),
        ("Album [Good Looking]", "Album [Good Looking]", None),
        ("Album [FLAC Remixes]", "Album [FLAC Remixes]", None),
        ("[HD]", "[HD]", None),
    ] {
        assert_eq!(
            Some(track("Artist", album, year)),
            track_in("Artist", folder),
            "{folder:?} keeps its format word",
        );
    }
}

#[test]
fn movie_scene_year_before_its_tags_is_the_year() {
    for (folder, title, year) in [
        ("Fight.Club.1999.1080p.BluRay.x264-GRP", "Fight Club", 1999),
        (
            "Blade.Runner.2049.2017.PROPER.1080p.BluRay.x264-GECKOS",
            "Blade Runner 2049",
            2017,
        ),
        (
            "2001.A.Space.Odyssey.1968.1080p.BluRay.x264-GRP",
            "2001 A Space Odyssey",
            1968,
        ),
        ("1917.2019.2160p.WEB-DL.x265-GRP", "1917", 2019),
        ("1984.1984.1080p.BluRay.x264-GRP", "1984", 1984),
        (
            "Avatar The Way of Water 2022 1080p WEB-DL",
            "Avatar The Way of Water",
            2022,
        ),
        ("Some Movie - 2024 1080p WEB-DL", "Some Movie", 2024),
    ] {
        assert_eq!(
            Some(movie(title, Some(year))),
            movie_in(folder),
            "{folder:?} reads as {title:?} of {year}",
        );
    }
}

#[test]
fn movie_number_that_is_no_scene_year_stays_in_the_title() {
    for (folder, title) in [
        ("1917", "1917"),
        ("Blade Runner 2049", "Blade Runner 2049"),
        ("Wonder Woman 1984", "Wonder Woman 1984"),
        (
            "Avatar The Way of Water 2022",
            "Avatar The Way of Water 2022",
        ),
        ("2012.1080p.BluRay.x264-GRP", "2012"),
        ("Movie.1800.1080p.BluRay.x264-GRP", "Movie 1800"),
        ("Movie.2150.1080p.WEB-DL", "Movie 2150"),
        ("Fahrenheit.451.1080p.BluRay.x264-GRP", "Fahrenheit 451"),
    ] {
        assert_eq!(
            Some(movie(title, None)),
            movie_in(folder),
            "{folder:?} keeps its number in the title",
        );
    }
}

#[test]
fn movie_bracketed_year_wins_over_a_scene_year() {
    assert_eq!(
        Some(movie("Blade Runner 2049", Some(2017))),
        movie_in("Blade Runner 2049 (2017) 1080p BluRay"),
        "the bracketed year is the year, the title keeps its number",
    );
}

#[test]
fn episode_scene_named_series_folder_drops_its_year() {
    assert_eq!(
        Some(LibraryName::Episode {
            series_title: "Doctor Who".to_owned(),
            season: 1,
            episode: 1,
            episode_title: None,
        }),
        parse_library_name(
            &["Doctor.Who.2005.1080p.WEB-DL", "S01E01.mkv"],
            MediaType::Tv,
        ),
        "a scene-named series folder reads without its year",
    );
}

#[test]
fn track_nested_bracket_group_stays_whole() {
    for folder in ["Album (Live [HD])", "Album [Live at Wembley (HD)]"] {
        assert_eq!(
            Some(track("Artist", folder, None)),
            track_in("Artist", folder),
            "{folder:?} keeps its balanced group",
        );
    }
}

#[test]
fn track_decorations_stay_when_no_title_word_would_remain() {
    for (folder, expected) in [
        ("(2014) [FLAC]", None),
        ("Artist - [FLAC]", Some(track("Artist", "Artist", None))),
        (
            "Artist - 2022",
            Some(track("Artist", "Artist - 2022", None)),
        ),
    ] {
        assert_eq!(
            expected,
            track_in("Artist", folder),
            "{folder:?} never reads as a bare tag or year",
        );
    }
}

#[test]
fn track_artist_folder_reading_as_nothing_keeps_the_album_prefix() {
    assert_eq!(
        Some(track("!!!", "!!! - Thr!!!er", None)),
        track_in("!!!", "!!! - Thr!!!er"),
        "an artist folder with no letters or digits names no prefix",
    );
}

#[test]
fn track_format_group_before_a_bracketed_year_comes_off() {
    for (folder, album) in [
        ("Album (Live) [WEB FLAC] (2014)", "Album (Live)"),
        ("Album (2014) [WEB FLAC]", "Album"),
    ] {
        assert_eq!(
            Some(track("Artist", album, Some(2014))),
            track_in("Artist", folder),
            "{folder:?} reads as {album:?} of 2014",
        );
    }
}

#[test]
fn parse_library_name_is_deterministic() {
    let segments = ["Show (2019)", "Season 01", "S01E01 - Title.mkv"];
    assert_eq!(
        parse_library_name(&segments, MediaType::Tv),
        parse_library_name(&segments, MediaType::Tv),
    );
}

#[test]
fn track_steps_over_part_folders_of_any_common_naming() {
    for part in [
        "Digital Media 01",
        "Digital Media 02",
        "12 Vinyl 01",
        "12\" Vinyl 2",
        "7\" Vinyl 1",
        "Vinyl 1",
        "Cassette 2",
        "SACD 1",
        "CD 1",
        "CD2",
        "Disc 1",
        "Disk 3",
        "Side A",
        "side b",
    ] {
        assert_eq!(
            Some(LibraryName::Track {
                artist: "KAYTRANADA".to_owned(),
                album: "TIMELESS".to_owned(),
                album_year: Some(2024),
                track_number: Some(1),
            }),
            parse_library_name(
                &["KAYTRANADA", "TIMELESS (2024)", part, "01 - Track.flac"],
                MediaType::Music,
            ),
            "{part:?} is a part of the album above it",
        );
    }
}

#[test]
fn track_steps_over_nested_part_folders() {
    assert_eq!(
        Some(track("Artist", "Album", None)),
        parse_library_name(
            &["Artist", "Album", "Vinyl 1", "Side A", "01 - Track.flac"],
            MediaType::Music,
        ),
        "a side folder in a vinyl folder is stepped over to the album above both",
    );
}

#[test]
fn a_part_folder_stays_when_no_album_folder_is_above_it() {
    assert_eq!(
        Some(track("Artist", "Digital Media 01", None)),
        parse_library_name(
            &["Artist", "Digital Media 01", "01 - Track.flac"],
            MediaType::Music,
        ),
        "a part folder with no album folder above it reads as the album",
    );
}

#[test]
fn volume_session_and_part_folders_are_albums() {
    for folder in ["Volume 1", "Vol 2", "Session 1", "Part 2", "Collaborations"] {
        assert_eq!(
            Some(track("Album", folder, None)),
            parse_library_name(
                &["Artist", "Album", folder, "01 - Track.flac"],
                MediaType::Music,
            ),
            "{folder:?} names an album, not a part",
        );
    }
}

#[test]
fn part_folders_differ_by_media() {
    for name in [
        "CD1",
        "cd 02",
        "Disc 2",
        "Disk 3",
        "Disc 2 - The Second",
        "Digital Media 01",
        "12 Vinyl 03",
        "12\" Vinyl 1",
        "Cassette 1",
        "SACD 2",
        "Side A",
        "Vinyl 1 Bonus",
    ] {
        assert!(
            is_part_folder(name, MediaType::Music),
            "{name:?} is a music part"
        );
    }
    for name in [
        "Volume 1",
        "Part 2",
        "Session 1",
        "Side",
        "Side AB",
        "Vinyl",
        "Digital Media",
        "Digital 01",
        "12 Vinyl",
        "Album",
        "",
    ] {
        assert!(
            !is_part_folder(name, MediaType::Music),
            "{name:?} is no music part"
        );
    }
    for name in ["CD1", "Disc 2", "disk 1"] {
        assert!(
            is_part_folder(name, MediaType::Movies),
            "{name:?} is a movie part"
        );
    }
    for name in ["Part 1", "Digital Media 01", "Side A", "Vinyl 1"] {
        assert!(
            !is_part_folder(name, MediaType::Movies),
            "{name:?} is no movie part"
        );
    }
}

#[test]
fn a_music_part_is_any_medium_folder() {
    let names = [
        "Unknown 01",
        "unknown 2",
        "Vinyl 1 - Bonus",
        "Cassette_2",
        "Vinyl1",
        "SACD.2",
        "Digital Media 02 - Bonus",
        "12\" Vinyl 01 - Side One",
    ];
    let refused: Vec<&str> = names
        .into_iter()
        .filter(|name| !is_part_folder(name, MediaType::Music))
        .collect();
    assert!(
        refused.is_empty(),
        "every medium folder is a music part, refused: {refused:?}"
    );
    for media in [MediaType::Movies, MediaType::Tv] {
        let taken: Vec<&str> = names
            .into_iter()
            .filter(|name| is_part_folder(name, media))
            .collect();
        assert!(
            taken.is_empty(),
            "no medium folder is a {media:?} part, taken: {taken:?}"
        );
    }
}

#[test]
fn a_title_holding_a_medium_word_is_no_music_part() {
    for name in [
        "Unknown Pleasures",
        "Unknown",
        "Sounds of the Vinyl 2",
        "Best of CD 2",
        "Vinyl Days 2",
        "123 Vinyl 1",
    ] {
        assert!(
            !is_part_folder(name, MediaType::Music),
            "{name:?} is no music part"
        );
    }
}

#[test]
fn a_track_in_a_medium_folder_reads_the_album_above_it() {
    for part in ["Unknown 01", "Vinyl 1 - Bonus", "Cassette_2"] {
        assert_eq!(
            Some(track("Artist", "Album", Some(2020))),
            parse_library_name(
                &["Artist", "Album (2020)", part, "01 - Track.flac"],
                MediaType::Music,
            ),
            "{part:?} is a disc of the album above it",
        );
    }
    assert_eq!(
        Some(track("Joy Division", "Unknown Pleasures", None)),
        track_in("Joy Division", "Unknown Pleasures"),
        "an album titled with a medium word stays the album",
    );
}

#[test]
fn movie_in_a_disc_folder_reads_the_title_above_it() {
    for part in ["CD1", "CD2", "Disc 1"] {
        assert_eq!(
            Some(movie("Movie", Some(2010))),
            parse_library_name(&["Movie (2010)", part, "movie.part.mkv"], MediaType::Movies),
            "{part:?} is a part of the movie above it",
        );
    }
}

#[test]
fn a_movie_part_word_is_its_title() {
    assert_eq!(
        Some(movie("Part 1", None)),
        parse_library_name(
            &[
                "Harry Potter and the Deathly Hallows",
                "Part 1",
                "movie.mkv"
            ],
            MediaType::Movies,
        ),
        "a Part folder names the movie",
    );
    assert_eq!(
        Some(movie("CD1", None)),
        parse_library_name(&["CD1", "movie.mkv"], MediaType::Movies),
        "a disc folder with no title folder above it names the movie",
    );
}

#[test]
fn a_season_folder_gives_the_season_a_leaf_lacks() {
    for (folder, leaf, season, episode) in [
        ("Series 2", "05 - Title.mkv", 2, 5),
        ("Season 1", "03 Title.mkv", 1, 3),
        ("Season 01", "S02E07 - Title.mkv", 2, 7),
    ] {
        assert_eq!(
            Some(LibraryName::Episode {
                series_title: "Show".to_owned(),
                season,
                episode,
                episode_title: None,
            }),
            parse_library_name(&["Show", folder, leaf], MediaType::Tv),
            "{folder}/{leaf} is S{season}E{episode}",
        );
    }
}

#[test]
fn an_episode_number_needs_a_season() {
    for segments in [
        &["Show", "05 - Title.mkv"][..],
        &["Show", "Extras", "05 - Title.mkv"][..],
        &["Show", "Series 2", "Title.mkv"][..],
    ] {
        assert_eq!(
            (None, None),
            (
                parse_library_name(segments, MediaType::Tv),
                library_episode(segments)
            ),
            "{segments:?} names no season for its episode number, so no episode",
        );
    }
}

#[test]
fn library_episode_reads_every_episode_and_the_folder_season() {
    assert_eq!(
        (
            EpisodeNumbers::new(1, vec![1, 2]),
            EpisodeNumbers::new(2, vec![5])
        ),
        (
            library_episode(&["Show", "Season 1", "S01E01E02 - Title.mkv"]),
            library_episode(&["Show", "Series 2", "05 - Title.mkv"]),
        ),
        "a multi-episode marker keeps both episodes, and a Series folder gives its season",
    );
}

#[test]
fn episode_numbers_hold_at_least_one_episode() {
    assert_eq!(
        None,
        EpisodeNumbers::new(1, Vec::new()),
        "a season with no episode is no episode numbers",
    );
}

#[test]
fn track_with_its_year_at_both_ends_reads_the_title_between() {
    assert_eq!(
        Some(track("Brock Berrigan", "2011 Beat Tape", Some(2011))),
        track_in("Brock Berrigan", "2011 Beat Tape (2011)"),
        "the title before the closing year, the year both ends name",
    );
}

#[test]
fn movie_with_its_year_at_both_ends_reads_the_title_between() {
    assert_eq!(
        Some(movie("1984", Some(1984))),
        movie_in("1984 (1984)"),
        "the title before the closing year, the year both ends name",
    );
}

// What `parse_library_name` reads from the track `01 - Track.flac` in the
// folder `artist/album`.
fn track_in(artist: &str, album: &str) -> Option<LibraryName> {
    parse_library_name(&[artist, album, "01 - Track.flac"], MediaType::Music)
}

// The track `track_in` should read: `album` and `album_year` under `artist`.
fn track(artist: &str, album: &str, album_year: Option<u16>) -> LibraryName {
    LibraryName::Track {
        artist: artist.to_owned(),
        album: album.to_owned(),
        album_year,
        track_number: Some(1),
    }
}

fn movie_in(folder: &str) -> Option<LibraryName> {
    parse_library_name(&[folder, "movie.mkv"], MediaType::Movies)
}

fn movie(title: &str, year: Option<u16>) -> LibraryName {
    LibraryName::Movie {
        title: title.to_owned(),
        year,
    }
}
