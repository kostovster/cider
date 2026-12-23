use super::{
    MAX_RELEASE_NAME_BYTES, TitledAlbum, clean_title, jaro_winkler, normalize, normalize_file_name,
    release_names_the_album, title_tokens,
};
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
