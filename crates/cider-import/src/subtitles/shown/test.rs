use std::time::Duration;

use crate::subtitles::rows::{At, Cue, Origin, Rows};

use super::{Shown, two_lines, write};

#[test]
fn the_file_is_written_in_this_form() {
    let shown = |start, end, text: &str| Shown {
        start: at(start),
        end: at(end),
        text: text.to_owned(),
    };
    assert_eq!(
        "1\n00:00:00,000 --> 00:00:01,040\nКъде е фарът?\n\n\
         2\n01:02:03,004 --> 11:00:00,000\n- Ето го.\n- Добре.\n",
        write(&[
            shown(0, 1_040, "Къде е фарът?"),
            shown(3_723_004, 39_600_000, "- Ето го.\n- Добре."),
        ]),
    );
    assert_eq!("", write(&[]));
}

#[test]
fn a_row_ends_before_the_next_and_never_lasts_over_seven_seconds() {
    for ((start, end, next), (until, room), what) in [
        ((1_000, 3_000, None), (4_500, 77), "it lingers at the end"),
        ((1_000, 3_000, Some(9_000)), (4_500, 77), "it lingers"),
        ((1_000, 3_000, Some(4_000)), (3_920, 64), "up to the next"),
        ((1_000, 3_000, Some(3_010)), (3_000, 44), "to its own end"),
        ((1_000, 3_000, Some(2_000)), (3_000, 44), "over the next"),
        ((1_000, 7_500, None), (8_000, 84), "not over seven seconds"),
        ((1_000, 20_000, None), (8_000, 84), "nor when it is longer"),
        ((1_000, 1_200, Some(1_250)), (1_200, 16), "a short one"),
    ] {
        let rows = rows_at(&[Some((start, end)), next.map(|next| (next, next + 500))]);
        let row = rows.spoken().next().expect("the first row is spoken");
        assert_eq!((at(until), room), (row.until(), row.room()), "{what}");
    }
}

#[test]
fn a_line_breaks_where_its_halves_are_even_or_at_a_comma() {
    for (text, shown) in [
        (
            "Forty-two characters stay on a single line",
            "Forty-two characters stay on a single line",
        ),
        (
            "Forty-three characters go over to a second.",
            "Forty-three characters\ngo over to a second.",
        ),
        (
            "The old lamp is out, and nobody came to see it.",
            "The old lamp is out,\nand nobody came to see it.",
        ),
        (
            "No, the lamp went out long before dawn and nobody saw it",
            "No, the lamp went out long\nbefore dawn and nobody saw it",
        ),
        (
            "Donaudampfschifffahrtsgesellschaftskapitänswitwe",
            "Donaudampfschifffahrtsgesellschaftskapitänswitwe",
        ),
    ] {
        assert_eq!(shown, two_lines(text));
    }
}

// Counted anew at every blank, these would take hours.
#[test]
fn a_text_of_a_million_signs_is_broken_in_the_middle() {
    let half = vec!["да"; 200_000].join(" ");
    assert_eq!(
        format!("{half}\n{half}"),
        two_lines(&format!("{half} {half}"))
    );
}

fn rows_at(times: &[Option<(u64, u64)>]) -> Rows {
    let cues = times
        .iter()
        .flatten()
        .map(|(start, end)| Cue {
            start: at(*start),
            end: at(*end),
            lines: vec!["Look.".to_owned()],
        })
        .collect();
    Rows::try_new(cues, Origin::Written).expect("something is said")
}

fn at(millis: u64) -> At {
    At::try_from(Duration::from_millis(millis)).expect("a time within the video")
}
