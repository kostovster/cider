use proptest::prelude::{any, prop_assert, prop_assert_eq, proptest};

use super::{
    FileTitle, MAX_DECORATIONS, MAX_TITLE_BYTES, SlotTitle, capped,
    cut_group_names_a_version_beyond, fold_to_base_letters, names_a_guest_beyond,
    names_a_version_beyond, normalise_for_match, set_aside_trailing_group, strip_feat_credit,
    strip_track_number_prefix,
};

proptest! {
    #[test]
    fn fold_to_base_letters_is_idempotent(text in any::<String>()) {
        let folded = fold_to_base_letters(&text);
        prop_assert_eq!(fold_to_base_letters(&folded), folded);
    }

    #[test]
    fn a_title_names_no_guest_beyond_itself(song in ".{0,40}", guests in ".{0,40}") {
        let title = format!("{song} (feat. {guests})");
        prop_assert!(!names_a_guest_beyond(&title, &title));
    }
}

#[test]
fn a_title_names_a_version_beyond_its_slot_only_as_the_title_rules_read_one() {
    let cases: &[(&str, &str, bool)] = &[
        ("Song (Original Mix)", "Song", false),
        ("Song (feat. Live Crew)", "Song", false),
        ("Song (Versi\u{f3}n Ac\u{fa}stica)", "Song", true),
        ("Song (Live)", "Song", true),
        ("Song - Live", "Song", true),
        ("Song (Live at Wembley)", "Song (Live)", false),
        ("Live Forever", "Live Forever", false),
    ];
    for &(file_title, slot_title, beyond) in cases {
        assert_eq!(
            beyond,
            names_a_version_beyond(file_title, slot_title),
            "whether {file_title:?} names a version beyond {slot_title:?}",
        );
    }
}

#[test]
fn a_title_names_a_guest_beyond_its_slot_only_as_the_title_rules_read_one() {
    let cases: &[(&str, &str, bool)] = &[
        ("The Pit (feat. Method Man)", "The Pit", true),
        ("The Pit (ft Method Man) ", "The Pit", true),
        (
            "Living The Life feat. Seth Troxler",
            "Living the Life",
            true,
        ),
        ("Song (Remix feat. Guest)", "Song (Remix)", true),
        ("Song (con Eli Wewentxu)", "Song", true),
        (
            "The Pit (feat. Method Man)",
            "The Pit featuring Method Man",
            false,
        ),
        ("The Pit", "The Pit (feat. Method Man)", false),
        (
            "The Pit (feat. Method Man & Redman)",
            "The Pit (feat. Method Man)",
            true,
        ),
        (
            "The Pit (feat. Method Man)",
            "The Pit (feat. Method Man & Redman)",
            false,
        ),
        ("Wu (feat. GZA)", "Wu (feat. RZA)", true),
        ("Song (feat. 椎名林檎)", "Song (feat. 東京事変)", true),
        ("Love (feat. Love)", "Love", true),
        (
            "Runnin' feat. Dame and Wallace Rice",
            "Runnin' (feat. Damé & Wallace Rice)",
            false,
        ),
        (
            "The Pit (feat. Method Man)",
            "The Pit ft. Method Man",
            false,
        ),
        (
            "Song (con Eli Wewentxu)",
            "Song (feat. Eli Wewentxu)",
            false,
        ),
        ("The Pit ", "The Pit", false),
        ("Live in Ft. Worth", "Live in Worth", false),
        ("Song (con orchestra)", "Song", false),
    ];
    for &(file_title, slot_title, beyond) in cases {
        assert_eq!(
            beyond,
            names_a_guest_beyond(file_title, slot_title),
            "whether {file_title:?} names a guest beyond {slot_title:?}",
        );
    }
}

#[test]
fn normalise_for_match_is_case_and_punctuation_insensitive() {
    assert_eq!(
        normalise_for_match("The Beatles"),
        normalise_for_match("the  beatles"),
    );
    assert_eq!(
        normalise_for_match("OK Computer"),
        normalise_for_match("OK Computer!"),
    );
    assert_eq!(
        normalise_for_match("Sgt Pepper's"),
        normalise_for_match("Sgt. Pepper's"),
    );
    assert_eq!("xtal", normalise_for_match("  Xtal  "));
    assert_eq!("", normalise_for_match("   !!!   "));
    assert_ne!(
        normalise_for_match("Airbag"),
        normalise_for_match("Paranoid Android"),
    );
}

#[test]
fn normalise_for_match_folds_accents_and_letters_to_ascii() {
    assert_eq!("telallas", normalise_for_match("Telall\u{e1}s"));
    assert_eq!("telallas", normalise_for_match("Telalla\u{301}s"));
    assert_eq!("bjorndal", normalise_for_match("Bj\u{f8}rndal"));
    assert_eq!("bjorndal", normalise_for_match("Bj\u{f6}rndal"));
    assert_eq!(
        "aero strasse lodz dorde thorn oeuvre",
        normalise_for_match(
            "\u{c6}r\u{f8} Stra\u{df}e \u{141}\u{f3}d\u{17a} \u{110}or\u{111}e \u{de}orn \u{153}uvre"
        ),
    );
    assert_eq!("", normalise_for_match("\u{30e9}\u{30a4}\u{30d6}"));
}

#[test]
fn normalise_for_match_folds_the_letters_no_decomposition_reaches() {
    let misread: Vec<String> = [
        ("\u{d0}or\u{111}e Bala\u{161}evi\u{107}", "dorde balasevic"),
        ("\u{126}al G\u{127}arg\u{127}ur", "hal gharghur"),
        ("K\u{131}rm\u{131}z\u{131}", "kirmizi"),
        ("\u{166}\u{167}", "tt"),
    ]
    .into_iter()
    .filter(|&(title, folded)| normalise_for_match(title) != folded)
    .map(|(title, folded)| {
        format!(
            "{title:?} -> {:?}, not {folded:?}",
            normalise_for_match(title)
        )
    })
    .collect();
    assert!(misread.is_empty(), "misread:\n{}", misread.join("\n"));
}

#[test]
fn fold_to_base_letters_keeps_the_case_of_each_letter() {
    assert_eq!("BJORN", fold_to_base_letters("BJ\u{d8}RN"));
    assert_eq!("AEGIR", fold_to_base_letters("\u{c6}GIR"));
    assert_eq!(
        "Strasse Dorde",
        fold_to_base_letters("Stra\u{df}e \u{d0}or\u{111}e")
    );
}

#[test]
fn normalise_for_match_folds_a_table_letter_under_an_accent() {
    assert_eq!("bjorn", normalise_for_match("Bj\u{1ff}rn"));
    assert_eq!("aeae", normalise_for_match("\u{1e2}\u{1fd}"));
}

#[test]
fn normalise_for_match_reads_the_catalan_middle_dot_as_a_word_break() {
    assert_eq!("col leccio", normalise_for_match("Co\u{140}lecci\u{f3}"));
    assert_eq!("col leccio", normalise_for_match("Col\u{b7}lecci\u{f3}"));
}

#[test]
fn strip_feat_credit_removes_credits_but_keeps_other_parentheticals() {
    // Parenthesised credit, every keyword spelling.
    assert_eq!(
        "Brave the Storm",
        strip_feat_credit("Brave the Storm (feat. DJ Ivan6)"),
    );
    assert_eq!(
        "Brave the Storm",
        strip_feat_credit("Brave the Storm (ft. DJ Ivan6)"),
    );
    assert_eq!(
        "Brave the Storm",
        strip_feat_credit("Brave the Storm (ft DJ Ivan6)"),
    );
    assert_eq!(
        "Brave the Storm",
        strip_feat_credit("Brave the Storm (featuring DJ Ivan6)"),
    );
    assert_eq!(
        "Friday Night",
        strip_feat_credit("Friday Night (feat. Panthurr & Jeff Kaale)"),
    );
    // Bare trailing credit, no parentheses — only feat/feat./featuring, NOT
    // bare ft (which false-positives on the "Ft." Fort abbreviation).
    assert_eq!(
        "Brave the Storm",
        strip_feat_credit("Brave the Storm feat. DJ Ivan6"),
    );
    assert_eq!(
        "High Steppin",
        strip_feat_credit("High Steppin featuring DJ Ivan6"),
    );
    // Bare `ft` is NOT a credit — "Ft." (Fort) must survive, so two Fort
    // titles stay distinct.
    assert_eq!("Live in Ft. Worth", strip_feat_credit("Live in Ft. Worth"),);
    assert_ne!(
        strip_feat_credit("Live in Ft. Worth"),
        strip_feat_credit("Live in Ft. Wayne"),
    );
    // A bare credit followed by a parenthetical qualifier is left untouched —
    // only a true trailing credit (nothing parenthesised after it) is cut, so
    // the "(Live)" qualifier is never dropped.
    assert_eq!(
        "Song feat. X (Live)",
        strip_feat_credit("Song feat. X (Live)"),
    );
    // Inside a bracket that closes after it, a credit before the version
    // word names who made the version and stays; one after it goes.
    assert_eq!(
        "Sabor Tropical (DJ Sabo Feat Dario Boente Remix)",
        strip_feat_credit("Sabor Tropical (DJ Sabo Feat Dario Boente Remix)"),
    );
    assert_eq!(
        "Seaside Suicide (Herma Puma remix)",
        strip_feat_credit(
            "Seaside Suicide (Herma Puma remix feat. Redkin Tha Ancient & Krash Slaughta)"
        ),
    );
    assert_eq!(
        "Song [A feat. B Remix]",
        strip_feat_credit("Song [A feat. B Remix feat. C] feat. D"),
    );
    assert_eq!(
        "Song (A remix) (Live)",
        strip_feat_credit("Song (A remix feat. B (of C)) (Live)"),
    );
    // A tag cut off before its bracket closes ends at the credit.
    assert_eq!(
        "Where's My.. (Megaman Mix",
        strip_feat_credit("Where's My.. (Megaman Mix Feat"),
    );
    // Non-feat parentheticals are preserved verbatim.
    assert_eq!("Song (Remix)", strip_feat_credit("Song (Remix)"));
    assert_eq!("Track (Live)", strip_feat_credit("Track (Live)"));
    assert_eq!(
        "Encore (Bonus Track)",
        strip_feat_credit("Encore (Bonus Track)")
    );
    // A credit-free title is untouched; the Pt./Part abbreviation residual
    // stays a distinct string.
    assert_eq!("Hazel Pt. 2", strip_feat_credit("Hazel Pt. 2"));
}

#[test]
fn a_group_naming_a_version_is_never_set_aside() {
    let titles = [
        "Song (Live)",
        "Song (Live at Wembley)",
        "Song (Instrumental)",
        "Song (Inst.)",
        "Song (Acoustic)",
        "Song (Radio Edit)",
        "Song (Extended Mix)",
        "Song (12\" Mix)",
        "Song (Original Club Mix)",
        "Song [Rufige Kru Remix]",
        "Song (A Cappella)",
        "Song (Demo)",
        "Song (Japanese Ver.)",
        "Song (Peel Session)",
        "Song (Dub)",
        "Song (VIP)",
        "Song (Rework)",
        "Song (Bootleg)",
        "Song (D-Bridge revoice)",
        "Song (VonStroke re-vamp)",
        "Song (Mang\u{2019}s Dumpy Re-Rub)",
        "Song (Octal Industries Reconstruction)",
        "Song (Re-Recorded)",
        "Song (Stripped)",
        "Song (Chopped Not Slopped)",
        "Song (Screwed)",
        "Song (Piano)",
        "Song (Orchestra)",
        "Song (En Vivo)",
        "Song (En Directo)",
        "Song (Director's Cut)",
        "Song (Outtakes)",
        "Song (Versi\u{f3}n Ac\u{fa}stica)",
        "Song (Ao Vivo)",
        "Song (\u{ff2c}\u{ff49}\u{ff56}\u{ff45})",
        "Song (\u{30e9}\u{30a4}\u{30d6})",
    ];
    for title in titles {
        assert_eq!(
            None,
            set_aside_trailing_group(title),
            "the group in {title:?} names a different recording",
        );
    }
}

#[test]
fn a_group_leaving_the_recording_alone_is_set_aside() {
    let titles = [
        "Song (120321_01)",
        "Song (122021_TRC8)",
        "Song (2011)",
        "Song (2011 Remaster)",
        "Song (Remastered)",
        "Song (Rufige Kru vs Submotive)",
        "Song (with Chris Gill)",
        "Song [Bonus Track]",
        "Song (feat. Live Crew)",
        "Song (feat. Bj\u{f6}rk)",
        "Song (Original Mix)",
        "Song (Original Version)",
    ];
    for title in titles {
        assert_eq!(
            Some("Song"),
            set_aside_trailing_group(title),
            "the group in {title:?} leaves the recording alone",
        );
    }
}

#[test]
fn decorations_stop_after_the_most_groups_set_aside() {
    let file = FileTitle::new("Song (a) (b) (c) (d) (e)", Some(1)).expect("a comparable title");
    assert_eq!(
        Some(MAX_DECORATIONS),
        file.decorations_to_agree(&SlotTitle::new("Song (a) (b)")),
        "the slot is reached once the cap's worth of groups is set aside",
    );
    assert_eq!(
        None,
        file.decorations_to_agree(&SlotTitle::new("Song (a)")),
        "a slot one group past the cap is never reached",
    );
}

#[test]
fn a_huge_title_tag_is_read_only_to_the_byte_cap() {
    let huge = format!("Song {}", "(x)".repeat(20_000));
    let file = FileTitle::new(&huge, Some(1)).expect("the title has text");
    assert_eq!(
        None,
        file.decorations_to_agree(&SlotTitle::new("Song")),
        "a 60 KB run of groups is never set aside down to the slot",
    );

    let slot_title = "x".repeat(MAX_TITLE_BYTES);
    let file =
        FileTitle::new(&format!("{slot_title} and more"), Some(1)).expect("the title has text");
    assert_eq!(
        Some(0),
        file.decorations_to_agree(&SlotTitle::new(&slot_title)),
        "text past the byte cap is never read",
    );
}

#[test]
fn capped_cuts_at_a_character_boundary() {
    let title = format!("a{}", "\u{e9}".repeat(600));
    assert_eq!(
        MAX_TITLE_BYTES - 1,
        capped(&title).len(),
        "the cut backs off to the boundary before a two-byte character",
    );
    assert_eq!("Song", capped("Song"), "a short title is untouched");
}

#[test]
fn strip_track_number_prefix_drops_only_the_files_own_number() {
    assert_eq!(
        Some("Pen Ar Bed (Extended Mix)"),
        strip_track_number_prefix("01. Pen Ar Bed (Extended Mix)", 1),
        "a zero-padded number and a dot",
    );
    assert_eq!(
        Some("Tough Times"),
        strip_track_number_prefix("2 - Tough Times", 2),
        "a spaced dash",
    );
    assert_eq!(
        Some("Title"),
        strip_track_number_prefix("  03) Title", 3),
        "leading space and a closing parenthesis",
    );
    assert_eq!(
        None,
        strip_track_number_prefix("02. Tough Times", 1),
        "another track's number stays",
    );
    assert_eq!(
        None,
        strip_track_number_prefix("7Seconds", 7),
        "digits running into letters are part of the title",
    );
    assert_eq!(
        None,
        strip_track_number_prefix("1979", 1979),
        "a numeric title has no body to keep",
    );
    assert_eq!(
        None,
        strip_track_number_prefix("05 - ", 5),
        "nothing follows the separator",
    );
    assert_eq!(
        None,
        strip_track_number_prefix("Pen Ar Bed", 1),
        "no leading number at all",
    );
    assert_eq!(
        None,
        strip_track_number_prefix("99999 Title", 1),
        "a number past u16 is no track number",
    );
}

#[test]
fn file_titles_agree_as_written() {
    let cases: &[(&str, &str)] = &[
        ("I Don't Want To See You", "I Don\u{2019}t Wanna See You"),
        ("Brave the Storm (feat. DJ Ivan6)", "Brave the Storm"),
        ("Breath and Breathe", "Breath & Breathe"),
        (
            "Sabor Tropical (DJ Sabo Feat Dario Boente Remix)",
            "Sabor Tropical (DJ Sabo ft. Dario Boente Remix)",
        ),
        (
            "Sabor Tropical (DJ Sabo ft Dario Boente Instrumental)",
            "Sabor Tropical (DJ Sabo featuring Dario Boente Instrumental)",
        ),
        (
            "Seaside Suicide (Herma Puma remix)",
            "Seaside Suicide (Herma Puma remix feat. Redkin Tha Ancient & Krash Slaughta)",
        ),
        (
            "Seaside Suicide (Herma Puma remix ft. Redkin Tha Ancient & Krash Slaughta)",
            "Seaside Suicide (Herma Puma remix feat. Redkin Tha Ancient & Krash Slaughta)",
        ),
        ("Blue Mist (M40 Mix - Feat Ben Mac)", "Blue Mist (M40 Mix)"),
        (
            "Where's My.. (Megaman Mix Feat",
            "Where\u{2019}s My\u{2026}? (Megaman mix)",
        ),
    ];
    for &(file_title, slot_title) in cases {
        let file = FileTitle::new(file_title, Some(9)).expect("a comparable title");
        assert_eq!(
            Some(0),
            file.decorations_to_agree(&SlotTitle::new(slot_title)),
            "{file_title:?} agrees with {slot_title:?} as written",
        );
    }
}

#[test]
fn file_titles_agree_once_decorations_are_set_aside() {
    let cases: &[(&str, &str, usize)] = &[
        (
            "Siamese Ghost (Rufige Kru vs Submotive)",
            "Siamese Ghost",
            1,
        ),
        ("Wrong Number", "Wrong Number (2011 Remaster)", 1),
        ("Song [Bonus] (2011 Remaster)", "Song", 2),
        ("Song (a) (b) (c)", "Song", MAX_DECORATIONS),
        ("01. Pen Ar Bed", "Pen Ar Bed", 1),
        ("01. Pen Ar Bed (120321_01)", "Pen Ar Bed", 2),
    ];
    for &(file_title, slot_title, decorations) in cases {
        let file = FileTitle::new(file_title, Some(1)).expect("a comparable title");
        assert_eq!(
            Some(decorations),
            file.decorations_to_agree(&SlotTitle::new(slot_title)),
            "{file_title:?} agrees with {slot_title:?} once {decorations} set aside, \
                 the leading track number counting as one",
        );
    }
}

#[test]
fn file_titles_never_agree_across_a_version_or_past_the_cap() {
    let cases: &[(&str, Option<u16>, &str, &str)] = &[
        (
            "Song (Live) [Bonus]",
            Some(1),
            "Song",
            "a version behind a decoration",
        ),
        (
            "Wrong Number",
            Some(1),
            "Wrong Number (extended)",
            "a version on the slot's side",
        ),
        (
            "01. Pen Ar Bed (Extended Mix)",
            Some(1),
            "Pen Ar Bed",
            "a version behind the number",
        ),
        (
            "Song (Live)",
            Some(1),
            "Song (Acoustic)",
            "groups set aside from one side only",
        ),
        (
            "Song (a) (b) (c) (d)",
            Some(1),
            "Song",
            "more groups than the cap",
        ),
        (
            "01. Pen Ar Bed",
            None,
            "Pen Ar Bed",
            "no resolved number to read away",
        ),
        ("Paranoid Android", Some(2), "Airbag", "a different title"),
        (
            "Sabor Tropical (DJ Sabo Feat Dario Boente Remix)",
            Some(7),
            "Sabor Tropical (DJ Sabo Feat Dario Boente Instrumental)",
            "two versions credited alike",
        ),
        (
            "Song (Live in Ft. Worth)",
            Some(1),
            "Song (Live in Ft. Lauderdale)",
            "two places, not one credit",
        ),
        (
            "Seaside Suicide (Herma Puma remix ft. Redkin)",
            Some(11),
            "Seaside Suicide (Herma Puma remix)",
            "a bare ft may be a place, so it is never set aside",
        ),
    ];
    for &(file_title, number, slot_title, why) in cases {
        let file = FileTitle::new(file_title, number).expect("a comparable title");
        assert_eq!(
            None,
            file.decorations_to_agree(&SlotTitle::new(slot_title)),
            "{file_title:?} never agrees with {slot_title:?}: {why}",
        );
    }
}

#[test]
fn part_numbers_agree_however_they_are_spelled() {
    let agree = |file: &str, slot: &str| {
        FileTitle::new(file, None)
            .and_then(|title| title.decorations_to_agree(&SlotTitle::new(slot)))
    };
    assert_eq!(Some(0), agree("Hazel Pt. 2", "Hazel Part Two"));
    assert_eq!(Some(0), agree("Hazel Pt. 1", "Hazel [Part One]"));
    assert_eq!(Some(0), agree("Hazel Part 2", "Hazel, Pt. 2"));
    assert_eq!(None, agree("Hazel Pt. 1", "Hazel Part Two"));
    assert_eq!(
        None,
        agree("One Two", "Pt Two"),
        "only a word after part is a number"
    );
}

#[test]
fn an_rmx_agrees_as_written_with_the_remix_it_abbreviates() {
    let cases: &[(&str, Option<u16>, &str)] = &[
        ("In The End (Club Rmx)", Some(5), "In the End (club remix)"),
        (
            "In The End (Techno Rmx)",
            Some(16),
            "In the End (Techno remix)",
        ),
        ("In The End (Club Rmx)", None, "In the End (club remix)"),
        ("In the End (club remix)", Some(5), "In The End (Club Rmx)"),
    ];
    for &(file_title, number, slot_title) in cases {
        let file = FileTitle::new(file_title, number).expect("a comparable title");
        assert_eq!(
            Some(0),
            file.decorations_to_agree(&SlotTitle::new(slot_title)),
            "{file_title:?} agrees as written with {slot_title:?}",
        );
    }
}

#[test]
fn an_rmx_names_the_version_a_remix_names_and_no_other() {
    let cases: &[(&str, &str, &str)] = &[
        (
            "In The End (Club Rmx)",
            "In the End (Techno remix)",
            "two remixes",
        ),
        ("In The End (Rmx)", "In the End", "a remix and the original"),
        ("In The End", "In the End (Rmx)", "the original and a remix"),
        (
            "By Myself (Marylin Manson Rmx)",
            "By Myself (Marilyn Manson remix)",
            "two remixers' names two letters apart",
        ),
    ];
    for &(file_title, slot_title, why) in cases {
        let file = FileTitle::new(file_title, Some(2)).expect("a comparable title");
        let slot = SlotTitle::new(slot_title);
        assert_eq!(
            (None, false),
            (
                file.decorations_to_agree(&slot),
                file.one_letter_from(&slot)
            ),
            "{file_title:?} never agrees with {slot_title:?}, nor is one letter from it: {why}",
        );
    }
}

#[test]
fn an_abbreviation_names_no_version_beyond_the_word_it_abbreviates() {
    let cases: &[(&str, &str, bool)] = &[
        ("In The End (Club Rmx)", "In the End (club remix)", false),
        ("In the End (club remix)", "In The End (Club Rmx)", false),
        (
            "By Myself (Marylin Manson Rmx)",
            "By Myself (Marilyn Manson remix)",
            false,
        ),
        ("Hazel (Pt. 2)", "Hazel (Part 2)", false),
        ("In The End (Club Rmx)", "In the End", true),
        ("In The End (Club Rmx)", "In the End (club mix)", true),
    ];
    for &(file_title, slot_title, beyond) in cases {
        assert_eq!(
            beyond,
            names_a_version_beyond(file_title, slot_title),
            "whether {file_title:?} names a version beyond {slot_title:?}",
        );
    }
}

#[test]
fn a_one_letter_typo_in_one_word_is_told_from_a_different_title() {
    let typo = |file: &str, slot: &str| {
        FileTitle::new(file, None).is_some_and(|title| title.one_letter_from(&SlotTitle::new(slot)))
    };
    assert!(typo("Knows", "Know"));
    assert!(typo("Quiet Down", "Quiet Dawn"));
    assert!(typo("Fontainbleau", "Fontainebleau"));
    assert!(!typo("Know", "Know"), "equal titles are no typo");
    assert!(!typo("Party 1999", "Party 1998"), "a number");
    assert!(!typo("Life", "Live"), "a version word");
    assert!(!typo("Side A", "Side B"), "a short word");
    assert!(!typo("Knows Dawn", "Know Down"), "two differing words");
    assert!(!typo("Knew It", "Know"), "a different word count");
    assert!(!typo("Know", "Knowing"), "two letters apart");
}

#[test]
fn a_title_cut_inside_a_group_names_a_version_only_by_its_whole_words() {
    let cases: &[(&str, &str, bool)] = &[
        ("Paranoid Android (Live at Glas", "Paranoid Android", true),
        (
            "Paranoid Android (Live at Glas",
            "Paranoid Android (Live)",
            false,
        ),
        (
            "Song Title That Runs (Remix by",
            "Song Title That Runs",
            true,
        ),
        (
            "A Song Title That Is Long (Liv",
            "A Song Title That Is Long",
            false,
        ),
        (
            "Trailing in the Wake (Only Chi",
            "Trailing in the Wake",
            false,
        ),
        ("Flashlight (Rae and Christian ", "Flashlight", false),
        ("Let it Go Feat the Pharcyde (G", "Let It Go", false),
        ("Song (feat. Live Crew and Some", "Song", false),
        ("Paranoid Android (2017 Remaste", "Paranoid Android", false),
        ("Song (Live)", "Song", false),
        ("Song - Live", "Song", false),
    ];
    for &(file_title, slot_title, beyond) in cases {
        assert_eq!(
            beyond,
            cut_group_names_a_version_beyond(file_title, slot_title),
            "whether the group {file_title:?} leaves open names a version beyond \
                 {slot_title:?}",
        );
    }
}

#[test]
fn a_typo_behind_the_files_own_track_number_is_a_typo() {
    let file = FileTitle::new("02 Knows", Some(2)).expect("a comparable title");
    assert!(file.one_letter_from(&SlotTitle::new("Know")));
}

#[test]
fn an_accent_never_makes_a_remixer_another_version() {
    assert_eq!(
        [false, true],
        [
            names_a_version_beyond(
                "Everything Up (Zizou) (d\u{c9}bruit Remix)",
                "Everything Up (Zizou) (dEbruit remix)",
            ),
            names_a_version_beyond("Song (Versi\u{f3}n Ac\u{fa}stica)", "Song"),
        ],
        "an accented remixer the slot spells without its accent names nothing beyond it, \
             an accented version word the slot lacks still does",
    );
}

#[test]
fn a_named_remix_agrees_with_its_apostrophe_and_mix_word_both_changed() {
    let reads_alike = |file: &str, slot: &str| {
        FileTitle::new(file, None).is_some_and(|title| title.reads_alike(&SlotTitle::new(slot)))
    };
    assert!(
        reads_alike(
            "Let It Go (Groove Armadas Country House Remix)",
            "Let It Go (Groove Armada's Country House mix)",
        ),
        "one remixer read with and without the apostrophe, remix and mix, reads alike",
    );
    assert!(
        !reads_alike(
            "Let It Go (Groove Armadas Remix)",
            "Let It Go (Other Crew Mix)"
        ),
        "two remixers still read apart",
    );
}

#[test]
fn a_space_between_a_letter_and_a_digit_does_not_matter() {
    let reads_alike = |file: &str, slot: &str| {
        FileTitle::new(file, None).is_some_and(|title| title.reads_alike(&SlotTitle::new(slot)))
    };
    assert_eq!(
        [true, true, false, false, false, false],
        [
            reads_alike("Latin1/4", "Latin 1/4"),
            reads_alike("Latin 1/4", "Latin1/4"),
            reads_alike("Part 12", "Part 1 2"),
            reads_alike("Part 1 2", "Part 12"),
            reads_alike("Alive", "A Live"),
            reads_alike("A Live", "Alive"),
        ],
        "a letter joins a digit across a space, never two digits or a one-letter word",
    );
}

#[test]
fn a_con_credit_naming_no_version_is_set_aside_like_feat() {
    let agree = |file: &str, number: Option<u16>, slot: &str| {
        FileTitle::new(file, number)
            .and_then(|title| title.decorations_to_agree(&SlotTitle::new(slot)))
    };
    assert_eq!(
        Some(0),
        agree(
            "016 - radio-chomio (con eli wewentxu y nekul n\u{fa}\u{f1}ez)",
            Some(16),
            "016 - Radio-chomio",
        ),
        "a Spanish guest credit goes whole, so the titles agree as written",
    );
    assert_eq!(
        None,
        agree("Song (con orchestra)", Some(1), "Song"),
        "a group opening with con that holds a version word names a version",
    );
    assert_eq!(
        None,
        agree("Chili Con Carne", Some(1), "Chili Carne"),
        "con outside a bracket is a word of the title",
    );
}

#[test]
fn a_title_without_comparable_text_is_untitled() {
    assert_eq!(
        None,
        FileTitle::new("   !!!   ", Some(1)),
        "a title of punctuation alone",
    );
    assert_eq!(
        None,
        FileTitle::new("(feat. Someone)", Some(1)),
        "a title that is only a feat credit",
    );
    assert!(
        FileTitle::new("Xtal", None).is_some(),
        "a plain title is comparable",
    );
}
