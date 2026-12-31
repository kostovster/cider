use std::time::Duration;

use cider_models::Spoken;
use cider_test_support::media_files;
use proptest::collection::vec;
use proptest::prelude::*;

use super::Sound;

// In frames, of which a second has 27.8.
const LONGEST: usize = 3_055;
const EARLIEST_CUT: usize = 1_375;
const TEN_SECONDS: usize = 278;
const FIFTEEN_SECONDS: usize = 416;

#[test]
fn a_sound_is_cut_in_the_last_pause_of_the_second_half_of_a_piece() {
    for (frames, pauses, ends) in [
        (0, &[][..], &[][..]),
        (100, &[], &[100]),
        (LONGEST, &[1_500], &[LONGEST]),
        // Without a pause.
        (10_000, &[], &[3_055, 6_110, 9_165, 10_000]),
        (4_000, &[EARLIEST_CUT - 1], &[LONGEST, 4_000]),
        // With one at either end of where a cut may lie, and between.
        (4_000, &[EARLIEST_CUT], &[EARLIEST_CUT, 4_000]),
        (4_000, &[LONGEST], &[LONGEST, 4_000]),
        (4_000, &[1_400, 2_900, 3_056], &[2_900, 4_000]),
        (6_500, &[2_000, 4_500], &[2_000, 4_500, 6_500]),
    ] {
        assert_eq!(
            ends,
            ends_of(&sound(frames, pauses)),
            "{frames} frames with pauses at {pauses:?}",
        );
    }
}

#[test]
fn a_cut_that_would_leave_less_than_ten_seconds_moves_back() {
    let frames = LONGEST + TEN_SECONDS;
    for (frames, pauses, ends) in [
        (
            LONGEST + 1,
            &[][..],
            [LONGEST + 1 - TEN_SECONDS, LONGEST + 1],
        ),
        (frames - 1, &[], [LONGEST - 1, frames - 1]),
        (frames, &[], [LONGEST, frames]),
        (frames - 1, &[2_000, LONGEST], [2_000, frames - 1]),
    ] {
        assert_eq!(
            ends,
            *ends_of(&sound(frames, pauses)),
            "{frames} frames with pauses at {pauses:?}",
        );
    }
}

#[test]
fn a_piece_is_cut_in_two_at_the_pause_nearest_its_middle() {
    for (frames, pauses, cut) in [
        (FIFTEEN_SECONDS, &[208][..], None),
        (FIFTEEN_SECONDS + 1, &[], Some(208)),
        (1_000, &[249, 751], Some(500)),
        (1_000, &[250], Some(250)),
        (1_000, &[750], Some(750)),
        (1_000, &[300, 610, 740], Some(610)),
    ] {
        let sound = sound(frames, pauses);
        let halves = sound.pieces()[0].halves();

        assert_eq!(
            cut.map(|cut| [0..cut, cut..frames]),
            halves.map(|halves| halves.map(|half| half.frames)),
            "{frames} frames with pauses at {pauses:?}",
        );
    }
}

#[test]
fn a_later_piece_is_cut_in_two_within_itself() {
    let sound = sound(4_000, &[100, LONGEST, 3_400]);

    let halves = sound.pieces()[1].halves().expect("34 seconds can be cut");

    assert_eq!(
        [LONGEST..3_400, 3_400..4_000],
        halves.map(|half| half.frames),
    );
}

#[test]
fn a_piece_is_the_frames_of_its_stretch() {
    let mp3 = media_files::numbered_sound(4_000);
    let sound = Sound::new(mp3.clone().into(), &[Duration::from_secs(72)]);

    let pieces = sound.pieces();
    let [first, second] = &*pieces else {
        panic!("a film of 144 seconds has two pieces: {pieces:?}");
    };

    assert_eq!(&mp3[..216 * 2_000], first.mp3(), "72 seconds");
    assert_eq!(&mp3[216 * 2_000..], second.mp3());
}

#[test]
fn an_answer_is_moved_to_the_times_of_the_film_and_ends_with_its_piece() {
    let sound = sound(4_000, &[2_000]);
    let line = |from, until| Spoken {
        from: Duration::from_secs(from),
        until: Duration::from_secs(until),
        text: "The boat leaves.".to_owned(),
    };

    let moved =
        sound.pieces()[1].at_film_times(vec![line(1, 3), line(60, 90), line(u64::MAX, u64::MAX)]);

    assert_eq!(
        vec![
            line(73, 75),
            line(132, 144),
            Spoken {
                from: Duration::MAX,
                ..line(0, 144)
            },
        ],
        moved,
    );
}

proptest! {
    #[test]
    fn the_pieces_of_any_sound_cover_it_once(
        frames in 0..25_000_usize,
        pauses in vec(0..25_000_usize, 0..60),
    ) {
        let sound = sound(frames, &pauses);

        let pieces = sound.pieces();

        let mut covered = 0;
        for piece in &pieces {
            prop_assert_eq!(covered, piece.frames.start, "no gap and no overlap");
            prop_assert!(piece.frames.len() <= LONGEST);
            prop_assert!(TEN_SECONDS <= piece.frames.len() || pieces.len() == 1);
            covered = piece.frames.end;
        }
        prop_assert_eq!(frames, covered);
    }

    #[test]
    fn the_halves_of_any_piece_cover_it_once(
        frames in 1..6_000_usize,
        pauses in vec(0..6_000_usize, 0..20),
    ) {
        let sound = sound(frames, &pauses);

        for piece in sound.pieces() {
            let halves = piece.halves();

            prop_assert_eq!(FIFTEEN_SECONDS < piece.frames.len(), halves.is_some());
            if let Some([first, second]) = halves {
                prop_assert_eq!(piece.frames.start, first.frames.start);
                prop_assert_eq!(first.frames.end, second.frames.start);
                prop_assert_eq!(piece.frames.end, second.frames.end);
                let least = piece.frames.len() / 4;
                prop_assert!(least <= first.frames.len() && least <= second.frames.len());
            }
        }
    }
}

fn sound(frames: usize, pauses: &[usize]) -> Sound {
    Sound {
        mp3: vec![0; frames * 216].into(),
        pauses: pauses.to_vec(),
    }
}

fn ends_of(sound: &Sound) -> Vec<usize> {
    sound
        .pieces()
        .into_iter()
        .map(|piece| piece.frames.end)
        .collect()
}
