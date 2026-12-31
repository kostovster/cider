use super::{MAX_RELEASE_NAME_BYTES, TitledAlbum, release_names_the_album};
use crate::ReleaseType;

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

fn wrongly_judged<'name>(judged: TitledAlbum<'_>, cases: &[(bool, &'name str)]) -> Vec<&'name str> {
    cases
        .iter()
        .filter(|(expected, name)| *expected != release_names_the_album(judged, name))
        .map(|(_, name)| *name)
        .collect()
}

#[test]
fn read_nfo_in_two_words_is_the_copy_mark_it_is_in_one() {
    assert_eq!(
        Vec::<&str>::new(),
        wrongly_judged(
            album("Marlo Vane", "When the Rain Comes, Dance in It"),
            &[
                (
                    true,
                    "Marlo Vane-When the Rain Comes Dance in It-(Retail CD)-READNFO-2010-GRP",
                ),
                (
                    true,
                    "Marlo Vane-When the Rain Comes Dance in It-(Retail CD)-READ NFO-2010-GRP",
                ),
                (
                    true,
                    "Marlo_Vane-When_the_Rain_Comes_Dance_in_It-WEB-2010-READ_NFO-GRP",
                ),
                (
                    false,
                    "Marlo Vane-When the Rain Comes Dance in It-READ-2010-GRP",
                ),
                (
                    false,
                    "Marlo Vane-When the Rain Comes Dance in It-NFO-2010-GRP",
                ),
                (
                    false,
                    "Marlo Vane-When the Rain Comes Dance in It-NFO READ-2010-GRP",
                ),
            ],
        ),
        "only `read` straight before `nfo` is the mark",
    );
}

#[test]
fn the_scene_group_may_end_in_the_mark_of_an_internal_release() {
    assert_eq!(
        Vec::<&str>::new(),
        wrongly_judged(
            album("Kessel & Rook", "Thirty"),
            &[
                (true, "Kessel and Rook-Thirty-WEB-2023-GRP INT"),
                (true, "Kessel and Rook-Thirty-WEB-2023-GRP_INT"),
                (true, "Kessel and Rook - Thirty (2023) 24-96 INT"),
                (false, "Kessel and Rook-Thirty-GRP INT"),
                (false, "Kessel and Rook-Thirty-WEB-2023-Live INT"),
                (false, "Kessel and Rook-Thirty-WEB-2023-Other Songs INT"),
                (false, "Kessel and Rook-Thirty-WEB-2023-GRP EXT"),
                (false, "Kessel and Rook-Thirty-WEB-2023- INT GRP"),
            ],
        ),
        "a group of one word may carry the mark behind a space",
    );
}

#[test]
fn a_bare_catalogue_number_is_passed_over_only_before_a_source_or_a_year() {
    assert_eq!(
        Vec::<&str>::new(),
        wrongly_judged(
            album("Kessel & Rook", "Thirty"),
            &[
                (true, "Kessel and Rook-Thirty-QXV400D-WEB-2023-GRP INT"),
                (true, "Kessel and Rook-Thirty-QXV400D-WEB-2023-GRP"),
                (true, "Kessel and Rook-Thirty-QXV400-2023-GRP"),
                (true, "Kessel and Rook-Thirty-QXV400D-WEB"),
                (true, "Kessel and Rook - Thirty - QXV400D - Vinyl - 2023"),
                (true, "Kessel and Rook-Thirty-[QXV40]-WEB-2023-GRP"),
                (false, "Kessel and Rook-Thirty-QXV400D-GRP"),
                (false, "Kessel and Rook-Thirty-QXV400D-FLAC-2023-GRP"),
                (false, "Kessel and Rook-Thirty QXV400D-WEB-2023-GRP"),
                (false, "Kessel and Rook-Thirty-QXV400D WEB-2023-GRP"),
                (false, "Kessel and Rook-Thirty-QXV400D-QXV401-WEB-2023-GRP"),
            ],
        ),
        "one catalogue number between two dashes, straight before a source or a year",
    );
}

#[test]
fn a_word_that_numbers_another_album_is_no_catalogue_number() {
    assert_eq!(
        Vec::<&str>::new(),
        wrongly_judged(
            album("Kessel & Rook", "Thirty"),
            &[
                (false, "Kessel and Rook-Thirty-PT2-WEB-2023-GRP"),
                (false, "Kessel and Rook-Thirty-VOL2-WEB-2023-GRP"),
                (false, "Kessel and Rook-Thirty-VOL12-WEB-2023-GRP"),
                (false, "Kessel and Rook-Thirty-400-WEB-2023-GRP"),
                (false, "Kessel and Rook-Thirty-LIVE1999-WEB-2023-GRP"),
                (false, "Kessel and Rook-Thirty-Q400-WEB-2023-GRP"),
                (false, "Kessel and Rook-Thirty-QXV400DE-WEB-2023-GRP"),
                (false, "Kessel and Rook-Thirty-400QXV-WEB-2023-GRP"),
            ],
        ),
        "a part, a volume, a bare number and a year glued to a word name another album",
    );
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
