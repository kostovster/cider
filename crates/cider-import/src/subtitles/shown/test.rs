use std::time::Duration;

use crate::subtitles::rows::At;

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

fn at(millis: u64) -> At {
    At::try_from(Duration::from_millis(millis)).expect("a time within the video")
}
