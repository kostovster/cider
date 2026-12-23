use super::{clean_title, jaro_winkler, normalize, normalize_file_name, title_tokens};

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
