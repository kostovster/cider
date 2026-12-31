use std::fs::File;
use std::io::Write as _;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use cider_core::SubtitleLanguage::Spanish;
use cider_storage::SubtitleChoices;
use cider_test_support::media_files;
use serde_json::json;
use tokio::net::unix::pipe;

use super::stand_in::{Asked, LISTENING_MODEL, Library, Models, completion, in_capitals, never};
use super::{drained, next_rest, run};

#[tokio::test]
async fn no_sound_goes_out_once_the_switch_went_off_while_it_was_read() {
    let library = Library::new().await;
    let film = library.film("Harbor Lights", 10).await;
    film.sounds(1, &[]);
    let sound = film.answer_file("mp3.out");
    std::fs::remove_file(&sound).expect("the sound comes later");
    make_fifo(&sound);
    library
        .store(SubtitleChoices {
            listening_model: Some(LISTENING_MODEL.to_owned()),
            ..library.choices(&[Spanish])
        })
        .await;
    let maker = library.maker();
    let live = maker.live.clone();
    let mut frames = maker.hub.subscribe();
    let running = tokio::spawn(run(maker));
    let mut sound = opened_once_it_is_read(&sound).await;
    drained(&mut frames);

    library.store(switched_off(&library)).await;
    live.settings_saved();
    sound
        .write_all(&media_files::numbered_sound(1))
        .expect("the sound goes to its reader");
    drop(sound);
    next_rest(&mut frames).await;
    running.abort();

    assert_eq!(Vec::<Asked>::new(), library.models.asked());
}

#[tokio::test]
async fn nothing_is_sent_after_the_switch_went_off() {
    let mut library = Library::new().await;
    let film = library.film("Harbor Lights", 10).await;
    film.says(&["There were 42 boats in the harbor.", "The keeper did."]);
    library.choose(&[Spanish]).await;
    // An answer without its number is asked for once more.
    library.models.answers_with(|asked| {
        (asked.nth == 0).then(|| {
            completion(&json!({"1": "Una casa junto al mar.", "2": "El guarda."}))
                .set_delay(Duration::from_secs(2))
        })
    });
    let maker = library.maker();
    let live = maker.live.clone();
    let mut frames = maker.hub.subscribe();
    let running = tokio::spawn(run(maker));
    library.models.wait_for(1).await;
    drained(&mut frames);

    library.store(switched_off(&library)).await;
    live.settings_saved();
    let before = library.models.asked().len();
    next_rest(&mut frames).await;
    running.abort();

    assert_eq!((1, 1), (before, library.models.asked().len()));
}

#[tokio::test]
async fn a_new_address_is_tried_at_once_while_the_old_one_hangs() {
    let library = Library::new().await;
    let film = library.film("Harbor Lights", 10).await;
    let mut old = Models::start().await;
    old.answers_with(|_asked| Some(never()));
    library
        .store(SubtitleChoices {
            url: Some(old.url()),
            ..library.choices(&[Spanish])
        })
        .await;
    let maker = library.maker();
    let live = maker.live.clone();
    let mut frames = maker.hub.subscribe();
    let running = tokio::spawn(run(maker));
    old.wait_for(1).await;
    drained(&mut frames);

    library.choose(&[Spanish]).await;
    live.settings_saved();
    next_rest(&mut frames).await;
    running.abort();

    assert_eq!(["cider.es.srt"], *film.subtitles());
    assert_eq!(
        (1, 1),
        (old.asked().len(), library.models.asked().len()),
        "nothing more goes to the old one",
    );
}

#[tokio::test]
async fn a_visit_cuts_nothing() {
    let mut library = Library::new().await;
    let film = library.film("Harbor Lights", 10).await;
    library.choose(&[Spanish]).await;
    library.models.answers_with(|asked| {
        (asked.nth == 0)
            .then(|| completion(&in_capitals(asked)).set_delay(Duration::from_millis(300)))
    });
    let maker = library.maker();
    let live = maker.live.clone();
    let mut frames = maker.hub.subscribe();
    let running = tokio::spawn(run(maker));
    library.models.wait_for(1).await;
    drained(&mut frames);

    live.wake();
    next_rest(&mut frames).await;
    running.abort();

    assert_eq!(1, library.models.asked().len(), "the piece is asked once");
    assert_eq!(["cider.es.srt"], *film.subtitles());
}

fn switched_off(library: &Library) -> SubtitleChoices {
    SubtitleChoices {
        make_subtitles: false,
        ..library.choices(&[Spanish])
    }
}

// Until the program that takes the sound out reads it, nobody can write to it.
async fn opened_once_it_is_read(fifo: &Path) -> File {
    let opened = async {
        loop {
            if let Ok(sender) = pipe::OpenOptions::new().open_sender(fifo) {
                return sender;
            }
            tokio::task::yield_now().await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), opened)
        .await
        .expect("the sound is read")
        .into_blocking_fd()
        .map(File::from)
        .expect("the open end of the pipe")
}

fn make_fifo(path: &Path) {
    let made = Command::new("mkfifo")
        .arg(path)
        .status()
        .expect("mkfifo runs");
    assert!(made.success(), "{made}");
}
