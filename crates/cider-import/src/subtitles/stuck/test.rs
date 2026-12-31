use std::ops::Range;
use std::time::Duration;

use cider_models::Spoken;
use cider_test_support::media_files;

use super::Judged;
use crate::subtitles::sound::{Piece, Sound};

const FRAME: Duration = Duration::from_millis(36);
// In frames: 14.4 seconds and 21.6.
const TOO_SHORT_TO_CUT: usize = 400;
const CUT_IN_TWO: usize = 600;
// The most frames within half a minute.
const TAKEN_IN_AT_ONCE: usize = 833;

const TALK: [&str; 7] = [
    "The boat leaves at nine.",
    "Who has the key?",
    "Ada has it.",
    "Then we wait.",
    "It is cold here.",
    "Close the door.",
    "Good night, Ben.",
];
// The model takes a second for it when it is stuck; at 30 characters a second it takes 600 ms to say.
const LOOP: &str = "Turn the light on.";
const ASKED: &str = "What is it?";
const IN_TURN: [Said; 2] = [("Is it lit?", 1_300), ("It is lit.", 800)];

// A line, and the milliseconds it lasts.
type Said = (&'static str, u64);

#[test]
fn a_model_that_repeats_itself_is_stuck() {
    let in_turn = IN_TURN.repeat(3);
    for (what, answer, is_stuck) in [
        ("four times on end", again(LOOP, &[1_400; 4]), true),
        ("three times", again(LOOP, &[1_400; 3]), false),
        ("two in turn, three times", in_turn.clone(), true),
        ("two in turn, five lines", in_turn[..5].to_vec(), false),
        (
            "in other letters",
            vec![
                ("Yes!", 700),
                ("yes", 700),
                ("YES...", 700),
                ("- Yes?", 700),
            ],
            true,
        ),
        ("without a word", again("...", &[2_000; 9]), false),
        ("nobody repeats anything", talk(5, 1_500), false),
    ] {
        let answer = [talk(1, 1_500), answer].concat();

        assert_eq!(is_stuck, is_heard_again(on_end(&answer)), "{what}");
    }
}

#[test]
fn a_model_that_lost_its_clock_is_stuck() {
    let lasting = |millis: &[u64]| {
        let lines: Vec<Said> = TALK.into_iter().zip(millis.iter().copied()).collect();
        on_end(&lines)
    };
    let six = [1_000, 950, 1_060, 1_000, 1_000, 1_000];
    for (what, answer, is_stuck) in [
        ("six lines of a second", lasting(&six), true),
        ("five", lasting(&six[..5]), false),
        (
            "a longer one among six",
            lasting(&[1_000, 1_000, 1_000, 1_061, 1_000, 1_000, 1_000]),
            false,
        ),
        (
            "a shorter one among six",
            lasting(&[1_000, 1_000, 1_000, 949, 1_000, 1_000, 1_000]),
            false,
        ),
        ("with short rests", apart(400, &six), true),
        ("with longer rests", apart(401, &six), false),
    ] {
        assert_eq!(is_stuck, is_heard_again(answer), "{what}");
    }
}

#[test]
fn a_line_that_covers_talk_the_model_left_out_is_heard_again() {
    // 65 characters, which need 5.4 seconds.
    let long = "The boat leaves at nine, and whoever has no key by then stays on.";
    for (what, answer, expected) in [
        (
            "16 characters in ten seconds",
            vec![(TALK[4], 10_000)],
            false,
        ),
        ("in more", vec![(TALK[4], 10_001)], true),
        ("65 in three times their need", vec![(long, 16_200)], false),
        ("in more", vec![(long, 16_201)], true),
        (
            "among others",
            [talk(3, 1_500), vec![(TALK[4], 12_000)]].concat(),
            true,
        ),
    ] {
        let sound = sound(TAKEN_IN_AT_ONCE + 1);
        let judged = Judged::of(&sound.pieces()[0], on_end(&answer));

        assert_eq!(expected, matches!(judged, Judged::Stuck(_)), "{what}");
    }
}

#[test]
fn a_piece_the_model_takes_in_at_once_is_not_heard_again_for_talk_left_out() {
    let answer = on_end(&[(TALK[4], 13_000)]);
    let sound = sound(TAKEN_IN_AT_ONCE);

    assert_eq!(
        Judged::Heard {
            lines: answer.clone(),
            left_out: Vec::new(),
        },
        Judged::of(&sound.pieces()[0], answer),
    );
}

#[test]
fn a_stuck_piece_is_to_be_heard_in_two() {
    let sound = sound(CUT_IN_TWO);
    let piece = &sound.pieces()[0];

    let judged = Judged::of(piece, on_end(&again(LOOP, &[1_000; 8])));

    let Judged::Stuck([first, second]) = judged else {
        panic!("it can be cut: {judged:?}");
    };
    assert_eq!(
        piece.mp3(),
        [first.mp3(), second.mp3()].concat(),
        "the halves are the piece",
    );
}

#[test]
fn what_nobody_says_goes_from_a_piece_too_short_to_cut() {
    for (what, lasting) in [
        ("a second for every line", &[1_000; 9][..]),
        ("eight times, a tenth of a second each", &[100; 8]),
        ("a little faster than anybody speaks", &[599; 4]),
        ("mostly a second each", &[1_000, 700, 1_000, 1_000, 700]),
    ] {
        let answer = [talk(2, 1_500), again(LOOP, lasting), talk(1, 1_800)].concat();
        let all = on_end(&answer);
        let (before, rest) = all.split_at(2);
        let (repeated, after) = rest.split_at(lasting.len());

        let (lines, left_out) = heard(all.clone());

        assert_eq!([before, after].concat(), lines, "{what}");
        assert_eq!(vec![stretch(repeated)], left_out, "{what}");
    }
}

#[test]
fn each_repeat_of_a_piece_is_judged_by_itself() {
    let sung = again("Row the boat home.", &[1_200; 4]);
    let stuck = again(LOOP, &[1_000; 4]);
    let all = on_end(&[sung, stuck.clone(), talk(1, 1_500), stuck].concat());

    let (lines, left_out) = heard(all.clone());

    assert_eq!([&all[..4], &all[8..9]].concat(), lines);
    assert_eq!(vec![stretch(&all[4..8]), stretch(&all[9..])], left_out);
}

#[test]
fn a_repeat_with_times_of_its_own_stays() {
    for (what, answer) in [
        (
            "somebody who asks again and again",
            again(ASKED, &[1_000, 2_000, 1_700, 2_000, 1_900, 2_200]),
        ),
        ("sung in time", again("Row the boat home.", &[3_000; 4])),
        ("half of it", again(ASKED, &[1_000, 700, 1_000, 700])),
        ("as fast as anybody speaks", again(LOOP, &[600; 5])),
        ("two in turn", IN_TURN.repeat(4)),
    ] {
        let answer = on_end(&answer);

        assert_eq!((answer.clone(), Vec::new()), heard(answer), "{what}");
    }
}

#[test]
fn lines_without_a_clock_stay_in_a_piece_too_short_to_cut() {
    let answer = on_end(&talk(7, 1_000));

    assert_eq!((answer.clone(), Vec::new()), heard(answer));
}

#[test]
fn an_empty_answer_holds_no_line() {
    assert_eq!((Vec::new(), Vec::new()), heard(Vec::new()));
}

// The model of this test writes the same of a stretch however it is cut.
#[test]
fn a_refrain_stays_and_a_loop_goes_however_often_the_sound_is_cut() {
    let refrain = again(
        ASKED,
        &[
            8_600, 1_000, 2_000, 1_700, 2_000, 1_900, 2_200, 2_000, 1_800,
        ],
    );
    let film = on_end(
        &[
            talk(5, 1_500),
            refrain,
            talk(3, 1_500),
            again(LOOP, &[1_000; 60]),
            talk(4, 1_500),
        ]
        .concat(),
    );
    let sound = sound(4_000);

    let mut start = Duration::ZERO;
    let (mut lines, mut left_out) = (Vec::new(), Vec::new());
    for piece in sound.pieces() {
        let (said, unsaid) = heard_out(&piece, start, &film);
        lines.extend(said);
        left_out.extend(unsaid);
        start += piece.length();
    }

    let begins = |line: &Spoken| (line.from, line.text.clone());
    let real: Vec<_> = film
        .iter()
        .filter(|line| line.text != LOOP)
        .map(begins)
        .collect();
    assert_eq!(real, lines.iter().map(begins).collect::<Vec<_>>());
    let told: Duration = left_out
        .iter()
        .map(|gone| gone.end.saturating_sub(gone.start))
        .sum();
    assert!(
        (Duration::from_secs(56)..=Duration::from_mins(1)).contains(&told),
        "the minute of the loop is told of but for the lines a cut goes through: {left_out:?}",
    );
}

fn talk(lines: usize, millis: u64) -> Vec<Said> {
    TALK.into_iter()
        .take(lines)
        .map(|text| (text, millis))
        .collect()
}

fn again(text: &'static str, lasting: &[u64]) -> Vec<Said> {
    lasting.iter().map(|millis| (text, *millis)).collect()
}

// Each line begins where the one before it ends.
fn on_end(lines: &[Said]) -> Vec<Spoken> {
    lines
        .iter()
        .scan(0, |at, (text, millis)| {
            let from = *at;
            *at += millis;
            Some(line(text, from, *millis))
        })
        .collect()
}

// So many milliseconds between them.
fn apart(rest: u64, lasting: &[u64]) -> Vec<Spoken> {
    TALK.into_iter()
        .zip(lasting)
        .scan(0, |at, (text, millis)| {
            let from = *at;
            *at += millis + rest;
            Some(line(text, from, *millis))
        })
        .collect()
}

fn line(text: &str, from: u64, millis: u64) -> Spoken {
    Spoken {
        from: Duration::from_millis(from),
        until: Duration::from_millis(from + millis),
        text: text.to_owned(),
    }
}

fn stretch(lines: &[Spoken]) -> Range<Duration> {
    lines[0].from..lines[lines.len() - 1].until
}

fn sound(frames: usize) -> Sound {
    Sound::new(media_files::numbered_sound(frames).into(), &[])
}

fn is_heard_again(answer: Vec<Spoken>) -> bool {
    let sound = sound(CUT_IN_TWO);
    matches!(Judged::of(&sound.pieces()[0], answer), Judged::Stuck(_),)
}

fn heard(answer: Vec<Spoken>) -> (Vec<Spoken>, Vec<Range<Duration>>) {
    let sound = sound(TOO_SHORT_TO_CUT);
    match Judged::of(&sound.pieces()[0], answer) {
        Judged::Heard { lines, left_out } => (lines, left_out),
        Judged::Stuck(halves) => panic!("too short to cut, but is: {halves:?}"),
    }
}

fn heard_out(
    piece: &Piece<'_>,
    start: Duration,
    film: &[Spoken],
) -> (Vec<Spoken>, Vec<Range<Duration>>) {
    let stretch = start..start + piece.length();
    let answer = film
        .iter()
        .filter(|line| stretch.contains(&line.from))
        .map(|line| Spoken {
            from: line.from.saturating_sub(start),
            until: line.until.saturating_sub(start),
            text: line.text.clone(),
        })
        .collect();
    match Judged::of(piece, answer) {
        Judged::Heard { lines, left_out } => (lines, left_out),
        Judged::Stuck([first, second]) => {
            let (mut lines, mut left_out) = heard_out(&first, start, film);
            let (more, also) = heard_out(&second, start + length(&first), film);
            lines.extend(more);
            left_out.extend(also);
            (lines, left_out)
        }
    }
}
