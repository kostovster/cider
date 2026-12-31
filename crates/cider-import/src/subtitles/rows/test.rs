use std::time::Duration;

use proptest::collection::vec;
use proptest::option;
use proptest::prelude::{Strategy, any, prop_assert, prop_assert_eq, proptest};
use proptest::sample::select;

use super::{At, Cue, NoRows, Origin, Row, RowNumber, Rows};

const START: u32 = 60_000;
const END: u32 = 70_000;

#[test]
fn sounds_and_speaker_names_leave_the_line_and_stay_in_the_text() {
    for (lines, said, written) in [
        (
            &["<i>MARA: [sighs] We are late.</i>"][..],
            &["We are late."][..],
            "MARA: [sighs] We are late.",
        ),
        (
            &["{\\an8}[door opens] DR. VALE:", "Come   in (quietly)."],
            &["Come in ."],
            "[door opens] DR. VALE: / Come in (quietly).",
        ),
        (
            &["[distant bells", "ringing] Do you hear it?"],
            &["Do you hear it?"],
            "[distant bells / ringing] Do you hear it?",
        ),
        (
            &["AB: is no name, nor is [this a sound."],
            &["AB: is no name, nor is [this a sound."],
            "AB: is no name, nor is [this a sound.",
        ),
        (
            &["Stay.", "- [footsteps]"],
            &["Stay."],
            "Stay. / - [footsteps]",
        ),
        (&["[thunder]"], &[], "[thunder]"),
        (&["(...) - ?"], &[], "(...) - ?"),
    ] {
        let row = row_between_others(lines);
        assert_eq!(
            (said, written),
            (&to_strs(row.said())[..], row.written().as_str()),
            "the lines {lines:?}",
        );
    }
}

#[test]
fn a_colon_behind_a_sound_goes_with_it() {
    for (lines, said) in [
        (&["(whispers): Quick."][..], &["Quick."][..]),
        (&["[whispers]:", "Quick."], &["Quick."]),
        (&["(whispers): MARA: Quick."], &["Quick."]),
        (&["MARA (whispers): Quick."], &["Quick."]),
        (&["MARA: (whispers): Quick."], &["Quick."]),
        (
            &["- (whispers): Quick.", "- [sighs] : Where?"],
            &["Quick.", "Where?"],
        ),
        (&["(whispers):"], &[]),
        (
            &["(whispers): One thing: be quick."],
            &["One thing: be quick."],
        ),
    ] {
        assert_eq!(
            said,
            &to_strs(row_between_others(lines).said())[..],
            "the lines {lines:?}",
        );
    }
}

#[test]
fn a_name_in_capitals_leaves_the_line() {
    for name in [
        "MARA",
        "DR. VALE",
        "O'VALE",
        "McVALE",
        "MacVALE",
        "KEEPER McVALE",
        "MAN 1",
        "MAN 2 ON PIER",
        "MARA & TOM",
        "MARA-LOU",
        "JOSÉ ÁVILA",
        "МАРА",
        "MARA, TOM, VALE",
    ] {
        assert_eq!(
            ["Quick."],
            row_between_others(&[&format!("{name}: Quick.")]).said(),
            "{name}",
        );
        assert_eq!(
            [""; 0],
            row_between_others(&[&format!("{name}:")]).said(),
            "{name} with nothing said",
        );
    }
}

#[test]
fn what_is_no_name_before_a_colon_stays() {
    for text in [
        "AB: quick.",
        "Mara: quick.",
        "Mac: quick.",
        "McVale: quick.",
        "2 MEN: quick.",
        "AT 9:30 WE LEAVE.",
        "MEET ME ON THE PIER AT 10:15.",
        "STOP! ONE THING: BE QUICK.",
        "LADIES AND GENTLEMEN, THE WINNER IS: MARA.",
    ] {
        assert_eq!([text], row_between_others(&[text]).said());
    }
}

#[test]
fn two_speakers_stay_apart() {
    for (lines, said) in [
        (
            &["- Where is the lamp?", "- On the pier."][..],
            &["Where is the lamp?", "On the pier."][..],
        ),
        (
            &["-MARA: Where is", "the lamp?", "- [laughs] On the pier."],
            &["Where is the lamp?", "On the pier."],
        ),
        (
            &["- Look [glass breaks", "loudly]", "- Where?"],
            &["Look", "Where?"],
        ),
        (
            &["- [laughs]", "- On the pier,", "as always."],
            &["On the pier, as always."],
        ),
        (&["- One of you, wait."], &["One of you, wait."]),
        (
            &["- One.", "- Two.", "- Three.", "- Four.", "- Five."],
            &["One.", "Two.", "Three.", "Four. Five."],
        ),
    ] {
        assert_eq!(
            said,
            &to_strs(row_between_others(lines).said())[..],
            "the lines {lines:?}",
        );
    }
}

#[test]
fn a_text_over_two_lines_is_one_sentence() {
    let row = row_between_others(&["The harbor is dark", "", "tonight."]);
    assert_eq!(["The harbor is dark tonight."], row.said());
    assert_eq!(["The harbor is dark", "tonight."], row.lines());
}

#[test]
fn a_slash_in_a_line_stays() {
    let row = row_between_others(&["North / south, and / or", "- neither."]);
    assert_eq!(["North / south, and / or neither."], row.said());
}

#[test]
fn a_song_is_not_spoken() {
    for lines in [
        &["♪ Lanterns on the water ♪"][..],
        &["♪ Lanterns on the water", "burning low ♪"],
        &["♪ Lanterns on the water"],
    ] {
        assert_eq!(
            Vec::<&str>::new(),
            to_strs(row_between_others(lines).said()),
            "the lines {lines:?}",
        );
    }
    assert_eq!(
        ["Listen."],
        row_between_others(&["♪ Lanterns ♪", "Listen."]).said(),
    );
}

#[test]
fn a_video_with_nothing_said_has_no_rows() {
    for cues in [
        vec![],
        vec![cue(0, 1_000, &["[thunder]"]), cue(2_000, 3_000, &["♪ ♪"])],
        vec![cue(0, 1_000, &["<i></i>", " "]), cue(2_000, 3_000, &[])],
        vec![cue(1_000, 1_000, &["Too short."]), cue(5, 4, &["Upside."])],
    ] {
        assert_eq!(Err(NoRows::Silent), Rows::try_new(cues, Origin::Written));
    }
}

#[test]
fn rows_go_by_time_and_number() {
    let rows = Rows::try_new(
        vec![
            cue(9_000, 10_000, &["Last."]),
            cue(1_000, 2_000, &["First."]),
            cue(2_500, 2_500, &["Gone."]),
            cue(3_000, 4_000, &["[wind]"]),
            cue(5_000, 6_000, &["Second."]),
        ],
        Origin::Written,
    )
    .expect("something is said");
    assert_eq!(
        vec!["First.", "[wind]", "Second.", "Last."],
        rows.all().iter().map(Row::written).collect::<Vec<_>>(),
    );
    assert_eq!(
        vec![
            (1, "First.".to_owned(), Some(At(5_000))),
            (3, "Second.".to_owned(), Some(At(9_000))),
            (4, "Last.".to_owned(), None),
        ],
        rows.spoken()
            .map(|spoken| (
                spoken.number().0,
                spoken.row().written(),
                spoken.next_start()
            ))
            .collect::<Vec<_>>(),
        "a row's number is its place among all, the next start that of the next spoken one",
    );
}

#[test]
fn a_heard_row_starts_as_long_before_its_end_as_its_text_needs() {
    for (text, start) in [
        // 26 characters at 13 a second, and 0.4 seconds.
        ("Twenty-six characters now.", END - 2_400),
        ("Yes.", END - 1_000),
        (
            "A sentence that goes on and on for as long as anybody at the table is \
             still willing to listen to it.",
            END - 7_000,
        ),
    ] {
        assert_eq!(
            (At(start), At(END)),
            times_of_only_row(text, START, Origin::Heard),
            "the heard text {text:?}",
        );
    }
    assert_eq!(
        (At(START), At(END)),
        times_of_only_row("Yes.", START, Origin::Written),
        "a written row keeps its times",
    );
}

#[test]
fn a_short_heard_row_keeps_its_start() {
    assert_eq!(
        (At(END - 900), At(END)),
        times_of_only_row("Yes.", END - 900, Origin::Heard),
    );
}

#[test]
fn a_short_heard_row_borrows_time_from_the_next() {
    // Each row says a word, so it needs one second and never starts sooner.
    for (heard, spaced, what) in [
        (
            &[(1_000, 1_300), (1_300, 4_000)][..],
            &[(1_000, 1_300), (3_000, 4_000)][..],
            "a row that starts late enough by itself stays",
        ),
        (
            &[(1_000, 1_300), (1_300, 2_200)],
            &[(1_000, 1_300), (2_080, 2_280)],
            "the next one starts when a second and two frames are over",
        ),
        (
            &[(1_000, 1_300), (1_300, 1_500)],
            &[(1_000, 1_300), (2_000, 2_200)],
            "it keeps a second until 1.5 seconds after its own end",
        ),
        (
            &[(1_000, 1_300), (1_300, 1_600), (2_600, 3_600)],
            &[(1_000, 1_300), (1_520, 1_720), (2_600, 3_600)],
            "it keeps a second until just before the one after it",
        ),
        (
            &[(1_000, 1_300), (1_300, 1_600), (1_900, 2_800)],
            &[(1_000, 1_300), (1_300, 1_600), (2_380, 2_800)],
            "no row starts sooner than it did, and the one after gives way to it in its turn",
        ),
    ] {
        assert_eq!(times(spaced), times_of(heard, Origin::Heard), "{what}");
        assert_eq!(times(heard), times_of(heard, Origin::Written), "as written");
    }
}

#[test]
fn a_heard_sound_stays_where_it_is_when_a_row_gives_way() {
    let rows = Rows::try_new(
        vec![
            cue(1_000, 1_300, &["Yes."]),
            cue(1_300, 2_200, &["No."]),
            cue(1_500, 2_500, &["[thunder]"]),
        ],
        Origin::Heard,
    )
    .expect("something is said");
    assert_eq!(
        vec![
            (At(1_000), "Yes.".to_owned()),
            (At(1_500), "[thunder]".to_owned()),
            (At(2_080), "No.".to_owned()),
        ],
        rows.all()
            .iter()
            .map(|row| (row.start(), row.written()))
            .collect::<Vec<_>>(),
        "the rows are in the order of time again",
    );
}

#[test]
fn a_time_is_a_duration_in_whole_milliseconds() {
    assert_eq!(Duration::from_millis(1_234), Duration::from(At(1_234)));
    assert_eq!(
        Ok(At(1_234)),
        At::try_from(Duration::from_micros(1_234_567))
    );
    assert!(
        At::try_from(Duration::from_hours(24 * 50)).is_err(),
        "fifty days are past the last time",
    );
}

#[test]
fn a_stored_text_that_breaks_a_rule_does_not_decode() {
    for (stored, reads) in [
        (
            r#"[[0,1000,["Yes."],["Yes."]],[1000,2000,["[wind]"],[]]]"#,
            true,
        ),
        (r#"[[0,1000,["[wind]"],[]]]"#, false),
        (
            r#"[[0,1000,["Yes."],["Yes."]],[1000,1000,["No."],["No."]]]"#,
            false,
        ),
        (
            r#"[[1000,2000,["Yes."],["Yes."]],[0,1000,["No."],["No."]]]"#,
            false,
        ),
        (r#"[[0,1000,["<i>Yes.</i>"],["Yes."]]]"#, false),
        (r#"[[0,1000,["Yes.",""],["Yes."]]]"#, false),
        ("[]", false),
        (r#"[[0,1000,["MAN 1: Yes."],["Yes."]]]"#, true),
        // Read while a name could hold no digit, and stored without what is said.
        (r#"[[0,1000,["MAN 1: Yes."],["MAN 1: Yes."]]]"#, false),
        (r#"[[0,1000,["MAN 1: Yes."]]]"#, false),
    ] {
        assert_eq!(
            reads,
            serde_json::from_str::<Rows>(stored).is_ok(),
            "whether {stored} reads as rows",
        );
    }
}

#[test]
fn a_row_number_is_written_as_a_number() {
    let number = RowNumber(12);
    assert_eq!("12", number.to_string());
    assert_eq!("12", serde_json::to_string(&number).expect("it serializes"));
    assert_eq!(
        number,
        serde_json::from_str("12").expect("a stored number reads"),
    );
}

proptest! {
    #[test]
    fn any_cues_build_rows_in_order_with_a_letter_in_each_line(cues in any_cues(), heard in any::<bool>()) {
        if let Ok(rows) = Rows::try_new(cues, origin(heard)) {
            prop_assert!(rows.all().is_sorted_by_key(Row::start));
            prop_assert!(rows.spoken().next().is_some(), "something is said");
            for row in rows.all() {
                prop_assert!(row.start() < row.end());
                prop_assert!(!row.lines().is_empty());
                prop_assert!(row.lines().iter().all(|line| !line.is_empty()));
                prop_assert!(row.said().len() <= 4);
                prop_assert!(
                    row.said().iter().all(|said| said.chars().any(char::is_alphanumeric)),
                    "each speaker of {row:?} says a word",
                );
            }
        }
    }

    #[test]
    fn stored_rows_read_back_as_they_were(cues in any_cues(), heard in any::<bool>()) {
        if let Ok(rows) = Rows::try_new(cues, origin(heard)) {
            let stored = serde_json::to_string(&rows).expect("rows serialize");
            prop_assert_eq!(
                rows,
                serde_json::from_str::<Rows>(&stored).expect("stored rows read"),
            );
        }
    }
}

const fn origin(heard: bool) -> Origin {
    if heard {
        Origin::Heard
    } else {
        Origin::Written
    }
}

// Texts made of the signs the rules look at, beside words and wholly free ones.
fn any_cues() -> impl Strategy<Value = Vec<Cue>> {
    let piece = select(vec![
        "- ", "-", "[", "]", "(", ")", "<", ">", "{", "}", "♪", ":", " / ", " ", "\n", "...",
        "MARA", "Mara", "McVALE", "&", ",", "lamp", "7", "é", "\u{a0}",
    ]);
    let line = (vec(piece, 0..8), option::weighted(0.2, any::<String>()))
        .prop_map(|(pieces, free)| pieces.concat() + &free.unwrap_or_default());
    let cue =
        (0_u32..20_000, 0_u32..9_000, vec(line, 0..6)).prop_map(|(start, length, lines)| Cue {
            start: At(start),
            end: At(start + length),
            lines,
        });
    vec(cue, 0..8)
}

fn cue(start: u32, end: u32, lines: &[&str]) -> Cue {
    Cue {
        start: At(start),
        end: At(end),
        lines: lines.iter().map(|line| (*line).to_owned()).collect(),
    }
}

// A row can only be seen in a video in which something is said.
fn row_between_others(lines: &[&str]) -> Row {
    let rows = Rows::try_new(
        vec![
            cue(0, 1_000, &["Before."]),
            cue(START, END, lines),
            cue(90_000, 91_000, &["After."]),
        ],
        Origin::Written,
    )
    .expect("the rows around it are spoken");
    match rows.all() {
        [_before, row, _after] => row.clone(),
        others => panic!("the lines {lines:?} make a row of their own: {others:?}"),
    }
}

fn times_of_only_row(text: &str, start: u32, origin: Origin) -> (At, At) {
    let rows = Rows::try_new(vec![cue(start, END, &[text])], origin).expect("the text is spoken");
    match rows.all() {
        [row] => (row.start(), row.end()),
        others => panic!("one cue makes one row: {others:?}"),
    }
}

fn times_of(cues: &[(u32, u32)], origin: Origin) -> Vec<(At, At)> {
    let cues = cues
        .iter()
        .map(|(start, end)| cue(*start, *end, &["Yes."]))
        .collect();
    Rows::try_new(cues, origin)
        .expect("something is said")
        .all()
        .iter()
        .map(|row| (row.start(), row.end()))
        .collect()
}

fn times(rows: &[(u32, u32)]) -> Vec<(At, At)> {
    rows.iter()
        .map(|(start, end)| (At(*start), At(*end)))
        .collect()
}

fn to_strs(texts: &[String]) -> Vec<&str> {
    texts.iter().map(String::as_str).collect()
}
