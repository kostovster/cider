use std::time::Duration;

use super::read;
use crate::subtitles::rows::{At, Cue};

#[test]
fn a_file_as_cider_writes_it_reads() {
    let text = "1\n00:00:01,000 --> 00:00:03,500\nThe boat leaves at nine.\n\n\
                2\n01:02:03,004 --> 01:02:05,006\n- Who is there?\n- Nobody.\n";

    assert_eq!(
        vec![
            cue(1_000, 3_500, &["The boat leaves at nine."]),
            cue(3_723_004, 3_725_006, &["- Who is there?", "- Nobody."]),
        ],
        read(text),
    );
}

#[test]
fn the_caption_reader_s_line_ends_and_odd_blocks_read() {
    let hours_past_99 = 100 * 3_600_000;
    let text = "\u{feff}1\r\n00:00:01,000 --> 00:00:02,000\r\nTwo lines\r\nof one.\r\n\r\n\
                00:00:03.000 --> 00:00:04.000 X1:40 X2:600\r\nNo number, dots.\r\n\r\n\
                3\r\n00:00:0x,000 --> 00:00:06,000\r\nA time that does not read.\r\n\r\n\
                4\r\n00:00:05 --> 00:00:06\r\nNo milliseconds.\r\n\r\n\
                a stray line\r\n\r\n\r\n\
                5\r\n100:00:00,000 --> 100:00:01,000\r\nLate.\r\n\r\n\
                6\r\n00:00:07,000 --> 00:00:08,000\r\n\r\n\
                7\r\n9999999:00:00,000 --> 9999999:00:01,000\r\nPast every time.";

    assert_eq!(
        vec![
            cue(1_000, 2_000, &["Two lines", "of one."]),
            cue(3_000, 4_000, &["No number, dots."]),
            cue(hours_past_99, hours_past_99 + 1_000, &["Late."]),
            cue(7_000, 8_000, &[]),
        ],
        read(text),
    );
}

fn cue(start: u64, end: u64, lines: &[&str]) -> Cue {
    let at = |millis| At::try_from(Duration::from_millis(millis)).expect("a time of a video");
    Cue {
        start: at(start),
        end: at(end),
        lines: lines.iter().map(|line| (*line).to_owned()).collect(),
    }
}
