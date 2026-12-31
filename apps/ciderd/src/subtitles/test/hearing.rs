use std::time::Duration;

use cider_api::SubtitleModelsView;
use cider_core::SubtitleLanguage::English;
use cider_storage::SubtitleChoices;
use cider_test_support::freeze_clock;
use jiff::SignedDuration;
use wiremock::ResponseTemplate;

use super::stand_in::{Film, LISTENING_MODEL, Library, SAMPLE, never, transcript};
use super::until_rest;

const LOOP: &str = "Turn the light on.";
const REPEATED: &str = "only repeated itself";

// Of 288 seconds, and in which frames it is heard when it pauses at 100 and 200.
const FRAMES: usize = 8_000;
const PAUSES: [f64; 2] = [100.0, 200.0];
const PIECES: [(usize, usize); 3] = [(0, 2_776), (2_777, 5_554), (5_555, 7_999)];

#[tokio::test]
async fn a_long_film_is_heard_piece_after_piece_at_its_own_times() {
    let library = listening().await;
    let film = library.film("Harbor Lights", 10).await;
    film.sounds(FRAMES, &PAUSES);

    until_rest(&mut library.work()).await;

    assert_eq!(PIECES, *asked_frames(&library));
    assert_eq!(
        ["00:00:01,000", "00:01:40,972", "00:03:20,980"],
        *starts(&film),
        "each piece begins its line after a second",
    );
}

#[tokio::test]
async fn a_stuck_piece_is_heard_again_in_two() {
    let log = crate::acquire::shared::test::capture();
    let library = listening().await;
    let film = library.film("Lanterns Lit Twice", 10).await;
    film.sounds(1_666, &[28.0]);
    library
        .models
        .answers_with(|asked| (asked.nth == 0).then(|| transcript(&stuck_from(1.0))));

    until_rest(&mut library.work()).await;

    assert_eq!(
        [(0, 1_665), (0, 776), (777, 1_665)],
        *asked_frames(&library)
    );
    assert_eq!(["00:00:01,000", "00:00:28,972"], *starts(&film));
    assert!(
        !film.read("cider.en.srt").contains(LOOP),
        "nothing of the first answer is kept",
    );
    assert!(
        !log.has_line_with(&["Lanterns Lit Twice", REPEATED]),
        "nothing is missing, so the log is silent",
    );
}

#[tokio::test]
async fn a_piece_that_stays_stuck_loses_only_the_repeat_and_the_log_tells_when() {
    let log = crate::acquire::shared::test::capture();
    let library = listening().await;
    let film = library.film("Lanterns Going Round", 10).await;
    // The second piece begins at 109.98 seconds and is too short to cut.
    film.sounds(3_334, &[]);
    library.models.answers_with(|asked| {
        (asked.frames() == Some((3_055, 3_333))).then(|| {
            let mut lines = vec![(0.0, 2.0, "The keeper did.")];
            lines.extend(stuck_from(2.0));
            lines.push((6.0, 8.0, "Good night."));
            transcript(&lines)
        })
    });

    until_rest(&mut library.work()).await;

    let text = film.read("cider.en.srt");
    assert_eq!(
        [true, true, true, false],
        [
            "Who left the lamp on?",
            "The keeper did.",
            "Good night.",
            LOOP,
        ]
        .map(|line| text.contains(line)),
        "{text}",
    );
    let told: Vec<String> = log
        .text()
        .lines()
        .filter(|line| line.contains("Lanterns Going Round") && line.contains(REPEATED))
        .map(ToOwned::to_owned)
        .collect();
    assert!(
        matches!(&*told, [line] if line.contains("0:01:51 to 0:01:55")),
        "one line with the time of the repeat: {told:?}",
    );
}

#[tokio::test]
async fn a_refused_piece_charges_its_title() {
    let library = listening().await;
    let film = library.film("Harbor Lights", 10).await;
    film.sounds(FRAMES, &PAUSES);
    library.models.answers_with(|asked| {
        (asked.frames() == Some(PIECES[1])).then(|| ResponseTemplate::new(400))
    });
    let mut work = library.work();

    until_rest(&mut work).await;

    assert_eq!(
        PIECES[..2],
        *asked_frames(&library),
        "the last piece is not asked for beside the others",
    );
    assert_eq!(Vec::<String>::new(), film.subtitles());
    assert_eq!(
        (None, Some(1)),
        (
            library.task().await,
            library
                .task_in(SignedDuration::from_hours(2))
                .await
                .map(|task| task.failures),
        ),
        "the title waits an hour",
    );
    assert_eq!(
        Some(SubtitleModelsView::Answering),
        library.view(&work).await.models,
    );
}

#[tokio::test]
async fn a_title_that_always_fails_at_a_later_piece_is_charged_and_the_rest_are_made() {
    let library = listening().await;
    let heavy = library.film("Harbor Lights", 20).await;
    heavy.sounds(FRAMES, &PAUSES);
    let film = library.film("Paper Lanterns", 10).await;
    film.sounds(500, &[]);
    library.models.answers_with(|asked| {
        (asked.frames() == Some(PIECES[1])).then(|| ResponseTemplate::new(500))
    });
    let mut work = library.work();
    let _frozen = freeze_clock();

    for minutes in [1, 2] {
        until_rest(&mut work).await;
        assert_eq!(
            0,
            library.models.asked_for(SAMPLE).len(),
            "two failures are still the address's",
        );
        tokio::time::advance(Duration::from_mins(minutes)).await;
    }
    until_rest(&mut work).await;

    assert_eq!(1, library.models.asked_for(SAMPLE).len());
    assert_eq!(
        (vec!["cider.en.srt".to_owned()], Vec::new()),
        (film.subtitles(), heavy.subtitles()),
    );
    assert_eq!(
        Some((heavy.video(), 1)),
        library
            .task_in(SignedDuration::from_hours(2))
            .await
            .map(|task| (task.video, task.failures)),
    );
}

#[tokio::test]
async fn a_test_in_the_middle_of_a_film_costs_one_piece() {
    let mut library = listening().await;
    let film = library.film("Harbor Lights", 10).await;
    film.sounds(FRAMES, &PAUSES);
    library
        .models
        .answers_with(|asked| (asked.nth == 1).then(never));
    let mut work = library.work();
    let turn = work.maker.turn.clone();

    let (_pause, tested) = tokio::join!(until_rest(&mut work), async {
        tokio::time::timeout(Duration::from_secs(10), library.models.wait_for(2))
            .await
            .expect("the second piece is asked for");
        turn.for_a_test(async { library.models.asked().len() })
            .await
    });

    assert_eq!(2, tested, "nothing is asked beside the Test");
    let [first, second, third] = PIECES;
    assert_eq!([first, second, second, third], *asked_frames(&library));
    assert_eq!(["cider.en.srt"], *film.subtitles());
}

// A library that wants English and has somebody to listen.
async fn listening() -> Library {
    let library = Library::new().await;
    library
        .store(SubtitleChoices {
            listening_model: Some(LISTENING_MODEL.to_owned()),
            ..library.choices(&[English])
        })
        .await;
    library
}

fn stuck_from(start: f64) -> [(f64, f64, &'static str); 4] {
    [0.0, 1.0, 2.0, 3.0].map(|at| (start + at, start + at + 1.0, LOOP))
}

// The first and the last frame of every sound that was sent.
fn asked_frames(library: &Library) -> Vec<(usize, usize)> {
    library
        .models
        .asked()
        .iter()
        .map(|asked| asked.frames().expect("a sound of numbered frames"))
        .collect()
}

fn starts(film: &Film) -> Vec<String> {
    film.read("cider.en.srt")
        .lines()
        .filter_map(|line| line.split_once(" --> "))
        .map(|(start, _end)| start.to_owned())
        .collect()
}
