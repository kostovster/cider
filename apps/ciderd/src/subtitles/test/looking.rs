use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt as _;
use std::time::Duration;

use cider_core::Stamp;
use cider_core::SubtitleLanguage::{Bulgarian, Spanish};
use cider_import::subtitles::MediaTools;
use cider_test_support::{as_plain_user, freeze_clock};

use crate::subtitles::LookBefore;

use super::stand_in::{AN_HOUR, Film, Library, PICTURE};
use super::until_rest;

const OLD_TEXT: &str = "of the old film";

#[tokio::test]
async fn twenty_five_missing_films_hold_no_readable_one_up() {
    let library = Library::new().await;
    for number in 0..25 {
        let film = library
            .recorded_film(&format!("Paper Lanterns {number}"), 20)
            .await;
        std::fs::remove_file(&film.path).expect("the film goes");
    }
    let film = library.film("Harbor Lights", 10).await;
    library.choose(&[Spanish]).await;
    let mut work = library.work();

    until_rest(&mut work).await;

    assert_eq!(["cider.es.srt"], *film.subtitles());
    let view = library.view(&work).await;
    assert_eq!((26, 26), (view.videos, view.looked));
}

#[tokio::test]
async fn a_copy_swapped_by_hand_loses_the_old_subtitles_and_a_touched_one_keeps_them() {
    let library = Library::new().await;
    let swapped = library.film("Harbor Lights", 10).await;
    let touched = library.film("Paper Lanterns", 20).await;
    let untouched = library.film("Northbound", 30).await;
    library.choose(&[Spanish]).await;
    until_rest(&mut library.work()).await;
    for film in [&swapped, &touched, &untouched] {
        film.puts("cider.es.srt", OLD_TEXT);
        film.puts("de.srt", "somebody else's");
    }

    std::fs::write(&swapped.path, "another cut of the film").expect("another copy");
    std::fs::write(&touched.path, "Paper Lanterns").expect("the same bytes");
    std::fs::File::open(&touched.path)
        .and_then(|file| file.set_modified(std::time::UNIX_EPOCH))
        .expect("another time");
    until_rest(&mut library.work()).await;

    assert_eq!(
        ["1\n", OLD_TEXT, OLD_TEXT],
        [&swapped, &touched, &untouched].map(|film| {
            let text = film.read("cider.es.srt");
            if text == OLD_TEXT { OLD_TEXT } else { "1\n" }
        }),
        "the other cut alone gets a text of its own",
    );
    assert_eq!(
        ["somebody else's"; 3],
        [&swapped, &touched, &untouched].map(|film| film.read("de.srt")),
    );
}

#[tokio::test]
async fn a_failed_look_still_takes_the_subtitles_of_a_swapped_copy() {
    let library = Library::new().await;
    let film = library.film("Harbor Lights", 10).await;
    library.choose(&[Spanish]).await;
    until_rest(&mut library.work()).await;
    film.puts("en.srt", "somebody else's");

    std::fs::write(&film.path, "half of another cut").expect("a copy under way");
    std::fs::remove_file(film.answer_file("ffprobe.json")).expect("it does not read yet");
    until_rest(&mut library.work()).await;

    assert_eq!(
        ["en.srt"],
        *film.subtitles(),
        "the next look no longer knows which file was there before",
    );
}

#[tokio::test]
async fn a_film_that_is_gone_takes_its_own_subtitles_alone() {
    let library = Library::new().await;
    let gone = library.film("Harbor Lights", 10).await;
    let twin = library.film("Paper Lanterns", 20).await;
    library.choose(&[Spanish]).await;
    until_rest(&mut library.work()).await;
    for film in [&gone, &twin] {
        film.puts("de.srt", "somebody else's");
        film.puts("Extended.cider.es.srt", "another film's");
        std::fs::remove_file(&film.path).expect("the film goes");
    }
    std::fs::write(twin.path.with_extension("mp4"), "the same film").expect("its twin");

    until_rest(&mut library.work()).await;

    assert_eq!(
        [
            vec!["Extended.cider.es.srt", "de.srt"],
            vec!["Extended.cider.es.srt", "cider.es.srt", "de.srt"],
        ],
        [gone.subtitles(), twin.subtitles()],
    );
}

#[test]
fn a_folder_that_does_not_read_keeps_every_subtitle() {
    let subtitles = as_plain_user(|| async {
        let library = Library::new().await;
        let film = library.film("Harbor Lights", 10).await;
        library.choose(&[Spanish]).await;
        until_rest(&mut library.work()).await;
        std::fs::remove_file(&film.path).expect("the film goes");

        // It lets nobody list it, though what it holds can be asked for by name.
        lock(&film, 0o300);
        until_rest(&mut library.work()).await;
        lock(&film, 0o700);

        film.subtitles()
    });

    assert_eq!(["cider.es.srt"], *subtitles);
}

#[tokio::test]
async fn a_library_that_is_not_mounted_loses_nothing() {
    let library = Library::new().await;
    let film = library.film("Harbor Lights", 10).await;
    library.choose(&[Spanish]).await;
    until_rest(&mut library.work()).await;
    let root = library.folder.path().join("movies");
    let elsewhere = library.folder.path().join("unmounted");

    std::fs::rename(&root, &elsewhere).expect("the disk goes");
    until_rest(&mut library.work()).await;
    std::fs::rename(&elsewhere, &root).expect("the disk comes back");
    until_rest(&mut library.work()).await;

    assert_eq!(["cider.es.srt"], *film.subtitles());
    assert_eq!(1, library.models.asked().len(), "nothing is made again");
}

#[tokio::test]
async fn a_look_at_a_film_replaced_under_the_same_id_and_name_is_not_kept() {
    let library = Library::new().await;
    let film = library.film("Harbor Lights", 10).await;
    film.answers("asked", "");
    let maker = library.maker();
    let tools = MediaTools::find(&maker.program_folders)
        .await
        .expect("the stand-ins");
    let turn = maker.adoptions.turn().await;

    let video = film.video();
    let look = maker.look_at(&tools, &video, LookBefore::None);
    let import = async {
        // The look is past its first question about the file by now, and waits for the turn.
        while film_was_not_asked(&film) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        std::fs::write(&film.path, "a better copy of the film").expect("the import lands");
        drop(turn);
    };
    let (looked, ()) = tokio::join!(look, import);

    looked.expect("the look is stored");
    assert_eq!(vec![None], library.seen().await, "it is looked at again");
}

#[tokio::test]
async fn a_look_that_failed_is_made_again_within_the_hour() {
    let library = Library::new().await;
    let film = library.film("Harbor Lights", 10).await;
    let listing = std::fs::read_to_string(film.answer_file("ffprobe.json")).expect("a listing");
    std::fs::remove_file(film.answer_file("ffprobe.json")).expect("the film does not read");
    library.choose(&[Spanish]).await;
    let mut work = library.work();
    let _frozen = freeze_clock();
    until_rest(&mut work).await;
    film.answers("ffprobe.json", &listing);

    tokio::time::advance(Duration::from_mins(59)).await;
    until_rest(&mut work).await;
    assert_eq!(vec![None], library.seen().await);

    tokio::time::advance(Duration::from_mins(1)).await;
    until_rest(&mut work).await;
    assert_eq!(["cider.es.srt"], *film.subtitles());
}

#[tokio::test]
async fn a_subtitle_somebody_removed_is_made_again_within_the_hour() {
    let library = Library::new().await;
    let film = library.film("Harbor Lights", 10).await;
    library.choose(&[Bulgarian]).await;
    let mut work = library.work();
    let _frozen = freeze_clock();
    until_rest(&mut work).await;
    std::fs::remove_file(film.subtitle("cider.bg.srt")).expect("somebody removes it");

    tokio::time::advance(AN_HOUR).await;
    until_rest(&mut work).await;

    assert_eq!(["cider.bg.srt"], *film.subtitles());
}

#[tokio::test]
async fn a_title_without_english_is_named_in_the_log_once() {
    let log = crate::acquire::shared::test::capture();
    let library = Library::new().await;
    let film = library.film("Lanterns Without Words", 10).await;
    film.lists(&[PICTURE]);
    library.choose(&[Spanish]).await;

    until_rest(&mut library.work()).await;
    until_rest(&mut library.work()).await;

    let named = log
        .text()
        .lines()
        .filter(|line| line.contains("Lanterns Without Words"))
        .map(|line| line.contains("no English was found"))
        .collect::<Vec<_>>();
    assert_eq!(vec![true], named);
}

fn film_was_not_asked(film: &Film) -> bool {
    std::fs::read(film.answer_file("asked"))
        .expect("the list of questions")
        .is_empty()
}

fn lock(film: &Film, mode: u32) {
    std::fs::set_permissions(film.folder(), Permissions::from_mode(mode))
        .expect("the folder takes another mode");
}

impl Library {
    // What each video was at its last look.
    async fn seen(&self) -> Vec<Option<Stamp>> {
        self.storage
            .subtitle_work()
            .looked()
            .await
            .expect("the looks read")
            .into_iter()
            .map(|looked| looked.seen)
            .collect()
    }
}
