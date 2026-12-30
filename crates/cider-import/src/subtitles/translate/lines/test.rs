use std::time::Duration;

use proptest::collection::vec;
use proptest::prelude::{Strategy, prop_assert, prop_assert_eq, proptest};
use proptest::sample::select;

use crate::subtitles::rows::{Cue, Origin, RowNumber, Rows, SpokenRow};
use crate::subtitles::translate::scripted;

use super::{Key, Piece, sentences};

#[test]
fn only_the_rows_of_one_sentence_are_joined() {
    let (half, rest_of_220) = ("a".repeat(100), "b".repeat(119));
    for (texts, expected) in [
        (
            &["When the lamp", "went out,", "we slept."][..],
            &["When the lamp went out, we slept."][..],
        ),
        (
            &["We slept.", "Did you?", "Yes: well;", "so--"],
            &["We slept.", "Did you?", "Yes: well;", "so--"],
        ),
        (
            &["She said \"no.\"", "(and left!)", "then"],
            &["She said \"no.\"", "then"],
        ),
        (
            &["one", "two", "three", "four", "five"],
            &["one two three four", "five"],
        ),
        (
            &[
                "[Mara] When the lamp",
                "[Mara whispering] went out,",
                "we slept",
            ],
            &["When the lamp went out, we slept"],
        ),
        (
            &["[Mara] When the lamp", "[Tom] What lamp"],
            &["When the lamp", "What lamp"],
        ),
        (
            &["and", "- Who?\n- Me,", "and Tom"],
            &["and", "Who?", "Me,", "and Tom"],
        ),
        (&[&half, &rest_of_220], &[&format!("{half} {rest_of_220}")]),
        (
            &[&half, &rest_of_220, "a"],
            &[&format!("{half} {rest_of_220}"), "a"],
        ),
    ] {
        let rows = scripted::rows(texts);
        let said: Vec<String> = sentences(rows.spoken())
            .iter()
            .flat_map(super::Sentence::said)
            .map(|(_key, said)| said)
            .collect();
        assert_eq!(expected, said, "the rows {texts:?}");
    }
}

#[test]
fn a_pause_of_two_seconds_ends_a_sentence() {
    for (pause, count) in [(0, 1), (1_999, 1), (2_000, 2)] {
        let cue = |start, text: &str| Cue {
            start: scripted::at(Duration::from_millis(start)),
            end: scripted::at(Duration::from_millis(start + 1_000)),
            lines: vec![text.to_owned()],
        };
        let rows = Rows::try_new(
            vec![cue(0, "When the lamp"), cue(1_000 + pause, "went out")],
            Origin::Written,
        )
        .expect("something is said");
        assert_eq!(count, sentences(rows.spoken()).len(), "after {pause} ms");
    }
}

#[test]
fn a_key_reads_back() {
    let rows = scripted::rows(&["One.", "- Two?\n- Three."]);
    let keys: Vec<Key> = sentences(rows.spoken())
        .iter()
        .flat_map(super::Sentence::said)
        .map(|(key, _said)| key)
        .collect();
    let stored = serde_json::to_string(&keys).expect("keys serialize");
    assert_eq!(r#"["1","2a","2b"]"#, stored);
    assert_eq!(
        keys,
        serde_json::from_str::<Vec<Key>>(&stored).expect("keys deserialize"),
    );
    for no_key in [r#""""#, r#""a""#, r#""2e""#, r#""2ab""#, r#""-1""#, "2"] {
        assert!(
            serde_json::from_str::<Key>(no_key).is_err(),
            "{no_key} names no line",
        );
    }
}

proptest! {
    #[test]
    fn every_spoken_row_is_in_exactly_one_line(texts in vec(any_row(), 1..200)) {
        let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
        let rows = scripted::rows(&[&["Look."], &texts[..]].concat());
        let spoken: Vec<RowNumber> = rows.spoken().map(SpokenRow::number).collect();
        let pieces = Piece::all(&rows);
        let in_pieces: Vec<Vec<RowNumber>> = pieces
            .iter()
            .map(|piece| {
                piece
                    .sentences(&rows)
                    .iter()
                    .flat_map(super::Sentence::rows)
                    .map(SpokenRow::number)
                    .collect()
            })
            .collect();
        prop_assert!(in_pieces.iter().all(|piece| (1..=40).contains(&piece.len())));
        prop_assert_eq!(&spoken, &in_pieces.concat());
        let whole: Vec<_> = sentences(rows.spoken());
        let cut: Vec<_> = pieces.iter().flat_map(|piece| piece.sentences(&rows)).collect();
        prop_assert_eq!(whole, cut);
    }
}

fn any_row() -> impl Strategy<Value = String> {
    select(vec![
        "When the lamp",
        "went out,",
        "we slept.",
        "- Who?\n- Me.",
        "[thunder]",
        "[Tom] and then",
    ])
    .prop_map(ToOwned::to_owned)
}
