use std::collections::BTreeSet;
use std::time::Duration;

use cider_api::{ServerEvent, SubtitleModelsView, SubtitlesView};
use cider_core::MediaType;
use cider_core::SubtitleLanguage::{Bulgarian, English, German, Spanish};
use cider_storage::SubtitleChoices;
use cider_test_support::{freeze_clock, media_files};
use serde_json::json;
use tempfile::TempDir;
use tokio::sync::broadcast::Receiver;

use super::{IDLE, SubtitleMaker, Then, Work, run};

use self::stand_in::{
    ENGLISH_SOUND, Library, Models, PICTURE, TRANSLATION, busy, completion, never,
};

mod hearing;
mod looking;
mod saves;
mod stand_in;
mod title;

#[tokio::test]
async fn nothing_runs_while_the_switch_is_off_but_the_look_a_visit_asked_for() {
    let library = Library::new().await;
    let film = library.film("Harbor Lights", 10).await;
    library
        .store(SubtitleChoices {
            make_subtitles: false,
            ..library.choices(&[Spanish])
        })
        .await;
    let maker = library.maker();
    let (live, stop) = (maker.live.clone(), maker.stop.clone());
    let mut frames = maker.hub.subscribe();
    let running = tokio::spawn(run(maker));

    assert_eq!(0, next_frame(&mut frames).await.looked, "nobody asked yet");
    live.wake();
    let seen = next_frame(&mut frames).await;
    stop.give();
    running.await.expect("a stop ends the work");

    assert_eq!((1, None), (seen.looked, seen.now));
    assert_eq!(
        (Vec::new(), Vec::new()),
        (library.models.asked(), film.subtitles()),
        "nothing is sent and nothing is made",
    );
}

#[tokio::test]
async fn a_video_gets_every_chosen_language_and_the_servers_hear_once() {
    let library = Library::new().await;
    let film = library.film("Harbor Lights", 10).await;
    library.choose(&[English, Bulgarian, Spanish]).await;
    let mut work = library.work();

    assert_eq!(Some(IDLE), until_rest(&mut work).await);

    assert_eq!(["cider.bg.srt", "cider.es.srt"], *film.subtitles());
    assert_eq!(
        "1\n00:00:01,000 --> 00:00:04,920\nWHO LEFT THE LAMP ON?\n\n\
         2\n00:00:05,000 --> 00:00:09,500\nTHE KEEPER DID.\n",
        film.read("cider.es.srt")
            .replace("\r\n", "\n")
            .trim_end()
            .to_owned()
            + "\n",
    );
    assert_eq!([MediaType::Movies], *library.server.refreshes());
    assert_eq!((Some(SubtitleModelsView::Answering), 2, 0), {
        let view = library.view(&work).await;
        (
            view.models,
            view.made,
            view.languages
                .iter()
                .filter(|count| count.language != German.into())
                .map(|count| count.lacking)
                .sum(),
        )
    },);
}

#[tokio::test]
async fn a_new_import_goes_before_the_next_old_title() {
    let library = Library::new().await;
    let oldest = library.film("Harbor Lights", 10).await;
    let old = library.film("Paper Lanterns", 20).await;
    library.choose(&[Spanish]).await;
    let mut work = library.work();
    rounds_until(&mut work, || !old.subtitles().is_empty()).await;

    let new = library.film("Northbound", 30).await;
    rounds_until(&mut work, || !new.subtitles().is_empty()).await;

    assert_eq!(
        Vec::<String>::new(),
        oldest.subtitles(),
        "the oldest waits for the new one",
    );
    until_rest(&mut work).await;
    assert_eq!(["cider.es.srt"], *oldest.subtitles());
}

#[tokio::test]
async fn an_unticked_language_is_not_made() {
    let library = Library::new().await;
    let film = library.long_film("Harbor Lights", 5).await;
    library.choose(&[Spanish, Bulgarian]).await;
    let mut work = library.work();
    rounds_until(&mut work, || {
        library.models.asked_for(TRANSLATION).len() == 4
    })
    .await;
    assert_eq!(
        Some(Spanish),
        library
            .task()
            .await
            .and_then(|task| task.draft)
            .map(|draft| draft.language),
        "the Spanish is begun",
    );

    library.choose(&[Bulgarian]).await;
    until_rest(&mut work).await;

    assert_eq!(["cider.bg.srt"], *film.subtitles());
}

#[tokio::test]
async fn a_stop_in_a_request_ends_at_once_and_loses_only_what_was_under_way() {
    let mut library = Library::new().await;
    let film = library.long_film("Harbor Lights", 6).await;
    library.choose(&[Spanish]).await;
    library
        .models
        .answers_with(|asked| (4 <= asked.nth).then(never));
    let maker = library.maker();
    let stop = maker.stop.clone();
    let running = tokio::spawn(run(maker));
    library.models.wait_for(6).await;

    stop.give();
    tokio::time::timeout(Duration::from_secs(5), running)
        .await
        .expect("the stop does not wait for the models")
        .expect("the work ends");

    library.models.answers_with(|_asked| None);
    let mut work = library.work();
    until_rest(&mut work).await;
    let pieces = library.models.asked_for(TRANSLATION);
    assert_eq!(["cider.es.srt"], *film.subtitles());
    assert_eq!(
        (8, 6),
        (
            pieces.len(),
            pieces
                .iter()
                .map(|asked| asked.prompt.as_str())
                .collect::<BTreeSet<_>>()
                .len(),
        ),
        "the two pieces under way are asked again, the four before them are not",
    );
}

#[tokio::test]
async fn a_busy_card_holds_everything_and_charges_no_title() {
    let library = Library::new().await;
    let films = [
        library.film("Harbor Lights", 10).await,
        library.film("Paper Lanterns", 20).await,
    ];
    library.choose(&[Spanish]).await;
    library.models.answers_with(|_asked| Some(busy()));
    let mut work = library.work();

    let pause = until_rest(&mut work).await;

    assert!(pause.is_some_and(|pause| pause <= IDLE), "{pause:?}");
    let view = library.view(&work).await;
    assert!(
        matches!(view.models, Some(SubtitleModelsView::NotAnswering { .. })),
        "{view:?}",
    );
    assert_eq!(None, view.now, "nothing is in the making");
    assert_eq!(1, library.models.asked().len(), "the other title waits too");
    assert_eq!(
        Some(0),
        library.task().await.map(|task| task.failures),
        "no title is charged",
    );
    until_rest(&mut work).await;
    assert_eq!(
        1,
        library.models.asked().len(),
        "nothing is asked meanwhile"
    );
    assert_eq!(
        [Vec::<String>::new(), Vec::new()],
        films.map(|film| film.subtitles()),
    );
}

#[tokio::test]
async fn the_wait_grows_to_fifteen_minutes_and_ends_with_the_first_answer() {
    let library = Library::new().await;
    let film = library.film("Harbor Lights", 10).await;
    library.choose(&[Spanish]).await;
    // The sample is refused as well, so nothing speaks for the title's own fault.
    library.models.answers_with(|_asked| Some(busy()));
    let mut work = library.work();
    let _frozen = freeze_clock();
    until_rest(&mut work).await;

    let mut asked = library.models.asked_for(TRANSLATION).len();
    for minutes in [1, 2, 4, 8, 15, 15] {
        tokio::time::advance(Duration::from_secs(60 * minutes - 1)).await;
        until_rest(&mut work).await;
        assert_eq!(
            asked,
            library.models.asked_for(TRANSLATION).len(),
            "{minutes} minutes are not over",
        );
        tokio::time::advance(Duration::from_secs(1)).await;
        until_rest(&mut work).await;
        asked += 1;
        assert_eq!(
            asked,
            library.models.asked_for(TRANSLATION).len(),
            "{minutes} minutes are over",
        );
    }

    library.models.answers_with(|_asked| None);
    tokio::time::advance(Duration::from_mins(15)).await;
    until_rest(&mut work).await;
    assert_eq!(["cider.es.srt"], *film.subtitles());
    assert_eq!(
        Some(SubtitleModelsView::Answering),
        library.view(&work).await.models,
    );
}

#[tokio::test]
async fn models_that_answer_again_are_not_called_silent() {
    let library = Library::new().await;
    library.film("Harbor Lights", 10).await;
    library.choose(&[Spanish]).await;
    library.models.answers_with(|asked| {
        Some(if asked.nth == 0 {
            busy()
        } else {
            completion(&json!({}))
        })
    });
    let mut work = library.work();
    let _frozen = freeze_clock();
    until_rest(&mut work).await;
    tokio::time::advance(Duration::from_mins(1)).await;
    until_rest(&mut work).await;
    assert_eq!(
        None,
        library.task().await,
        "the title was answered and charged"
    );

    assert_eq!(
        Some(SubtitleModelsView::Answering),
        library.view(&work).await.models,
    );
}

#[tokio::test]
async fn a_new_address_is_tried_at_once_and_the_old_verdict_goes() {
    let library = Library::new().await;
    let film = library.film("Harbor Lights", 10).await;
    let old = Models::start().await;
    old.answers_with(|_asked| Some(busy()));
    library
        .store(SubtitleChoices {
            url: Some(old.url()),
            ..library.choices(&[Spanish])
        })
        .await;
    let mut work = library.work();
    until_rest(&mut work).await;
    assert!(
        matches!(
            library.view(&work).await.models,
            Some(SubtitleModelsView::NotAnswering { .. }),
        ),
        "the first address does not answer",
    );

    library
        .store(SubtitleChoices {
            make_subtitles: false,
            ..library.choices(&[Spanish])
        })
        .await;
    until_rest(&mut work).await;
    assert_eq!(
        None,
        library.view(&work).await.models,
        "nothing is known of the new address",
    );

    library.choose(&[Spanish]).await;
    until_rest(&mut work).await;
    assert_eq!(["cider.es.srt"], *film.subtitles(), "no wait is left");
}

#[tokio::test]
async fn a_stop_before_the_servers_are_told_is_made_good_after_the_start() {
    let library = Library::new().await;
    let film = library.film("Harbor Lights", 10).await;
    library.choose(&[Spanish]).await;
    rounds_until(&mut library.work(), || !film.subtitles().is_empty()).await;
    assert_eq!(Vec::<MediaType>::new(), library.server.refreshes());

    until_rest(&mut library.work()).await;

    assert_eq!([MediaType::Movies], *library.server.refreshes());
}

#[tokio::test]
async fn a_stop_once_the_subtitle_stands_forgets_no_media_server() {
    let library = Library::new().await;
    let film = library.film("Harbor Lights", 10).await;
    library.choose(&[Spanish]).await;
    let maker = library.maker();
    let stop = maker.stop.clone();
    let running = tokio::spawn(run(maker));
    let stands = async {
        while film.subtitles().is_empty() {
            tokio::task::yield_now().await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), stands)
        .await
        .expect("the subtitle is put beside its video");
    stop.give();
    running.await.expect("the work ends");
    assert_eq!(
        Vec::<MediaType>::new(),
        library.server.refreshes(),
        "nobody was told yet",
    );

    until_rest(&mut library.work()).await;

    assert_eq!(["cider.es.srt"], *film.subtitles());
    assert_eq!([MediaType::Movies], *library.server.refreshes());
}

#[tokio::test]
async fn the_servers_are_told_while_the_models_are_silent() {
    let library = Library::new().await;
    let done = library.film("Harbor Lights", 20).await;
    library.film("Paper Lanterns", 10).await;
    library.choose(&[Spanish]).await;
    let mut work = library.work();
    rounds_until(&mut work, || !done.subtitles().is_empty()).await;
    library.models.answers_with(|_asked| Some(busy()));

    until_rest(&mut work).await;

    assert_eq!([MediaType::Movies], *library.server.refreshes());
}

#[tokio::test]
async fn an_episode_is_told_to_the_library_it_is_in() {
    let library = Library::new().await;
    let episode = library.episode("Northbound", 3, 10).await;
    library.choose(&[Spanish]).await;
    let mut work = library.work();
    let mut frames = work.maker.hub.subscribe();

    until_rest(&mut work).await;

    assert_eq!(["cider.es.srt"], *episode.subtitles());
    assert_eq!([MediaType::Tv], *library.server.refreshes());
    let titles: BTreeSet<String> = drained(&mut frames)
        .into_iter()
        .filter_map(|view| view.now.map(|now| now.title))
        .collect();
    assert_eq!(BTreeSet::from(["Northbound S01E03".to_owned()]), titles);
}

#[tokio::test]
async fn sound_without_a_listening_model_is_counted_in_the_log() {
    let log = crate::acquire::shared::test::capture();
    let library = Library::new().await;
    // No other test of this binary has as many.
    for number in 1..=17 {
        let film = library.film(&format!("Harbor Lights {number}"), 10).await;
        film.lists(&[PICTURE, ENGLISH_SOUND]);
    }
    library.choose(&[German]).await;

    until_rest(&mut library.work()).await;

    assert!(
        log.has_line_with(&["German 17", "in their sound alone"]),
        "the videos that wait for a listening model are counted",
    );
}

#[tokio::test]
async fn a_test_cuts_in_and_the_pieces_are_asked_again() {
    let mut library = Library::new().await;
    let film = library.long_film("Harbor Lights", 2).await;
    library.choose(&[Spanish]).await;
    library
        .models
        .answers_with(|asked| (asked.nth < 2).then(never));
    let mut work = library.work();
    let turn = work.maker.turn.clone();

    let (_pause, tested) = tokio::join!(until_rest(&mut work), async {
        library.models.wait_for(2).await;
        turn.for_a_test(async { library.models.asked().len() })
            .await
    });

    assert_eq!(2, tested, "nothing is asked beside the Test");
    assert_eq!(4, library.models.asked().len(), "both pieces come again");
    assert_eq!(["cider.es.srt"], *film.subtitles());
}

#[tokio::test]
async fn missing_programs_hold_everything() {
    let library = Library::new().await;
    let film = library.film("Harbor Lights", 10).await;
    library.choose(&[Spanish]).await;
    let nowhere = TempDir::new().expect("an empty folder");
    let mut work = Work::new(SubtitleMaker {
        program_folders: vec![nowhere.path().to_owned()],
        ..library.maker()
    });

    assert_eq!(Some(IDLE), until_rest(&mut work).await);
    let view = library.view(&work).await;
    assert_eq!((true, 0), (view.tools_missing, view.looked));

    work.maker.program_folders.push(media_files::media_tools());
    until_rest(&mut work).await;
    assert!(!library.view(&work).await.tools_missing);
    assert_eq!(
        ["cider.es.srt"],
        *film.subtitles(),
        "programs that came later are found without a restart",
    );
}

async fn next_frame(frames: &mut Receiver<ServerEvent>) -> SubtitlesView {
    let frame = tokio::time::timeout(Duration::from_secs(10), frames.recv())
        .await
        .expect("the work says how far it is")
        .expect("the hub is open");
    match frame {
        ServerEvent::SubtitlesProgress(view) => view,
        other => panic!("only the subtitles are told of here, got {other:?}"),
    }
}

// The first frame from now on with nothing in the making.
async fn next_rest(frames: &mut Receiver<ServerEvent>) -> SubtitlesView {
    loop {
        let view = next_frame(frames).await;
        if view.now.is_none() {
            return view;
        }
    }
}

fn drained(frames: &mut Receiver<ServerEvent>) -> Vec<SubtitlesView> {
    std::iter::from_fn(|| frames.try_recv().ok())
        .filter_map(|frame| match frame {
            ServerEvent::SubtitlesProgress(view) => Some(view),
            _ => None,
        })
        .collect()
}

async fn until_rest(work: &mut Work) -> Option<Duration> {
    loop {
        if let Then::Rest(pause) = work.round(false).await {
            return pause;
        }
    }
}

async fn rounds_until<D>(work: &mut Work, done: D)
where
    D: Fn() -> bool,
{
    while !done() {
        assert!(
            matches!(work.round(false).await, Then::GoOn),
            "the work rests before it came so far",
        );
    }
}
