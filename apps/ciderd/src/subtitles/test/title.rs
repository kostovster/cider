use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use cider_api::SubtitleModelsView;
use cider_common::base_url::BaseUrl;
use cider_core::SubtitleLanguage::{self, English, Spanish};
use cider_metadata::tmdb::{TmdbConfig, TmdbProvider};
use cider_storage::{SubtitleChoices, Video};
use cider_test_support::freeze_clock;
use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};
use url::Url;
use wiremock::matchers::path_regex;
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::stand_in::{
    Asked, ENGLISH_SOUND, LISTENING_MODEL, Library, PICTURE, SAMPLE, SPEAKERS, STORY, TRANSLATION,
    completion,
};
use super::{rounds_until, until_rest};

#[tokio::test]
async fn a_begun_language_is_finished_after_a_restart() {
    let library = Library::new().await;
    let film = library.long_film("Harbor Lights", 6).await;
    library.choose(&[Spanish]).await;
    rounds_until(&mut library.work(), || library.models.asked().len() == 4).await;

    until_rest(&mut library.work()).await;

    assert_eq!(["cider.es.srt"], *film.subtitles());
    let asked: BTreeSet<String> = library
        .models
        .asked()
        .into_iter()
        .map(|asked| asked.prompt)
        .collect();
    assert_eq!(
        (6, 6),
        (library.models.asked().len(), asked.len()),
        "no piece is asked for twice",
    );
}

#[tokio::test]
async fn four_pieces_go_out_at_once_and_a_failed_one_costs_only_itself() {
    let mut library = Library::new().await;
    let film = library.long_film("Harbor Lights", 4).await;
    library.choose(&[Spanish]).await;
    // Refused for good, so the title is charged and the address is not.
    library.models.answers_with(|asked| {
        asked
            .prompt
            .contains("row 90.")
            .then(|| ResponseTemplate::new(400))
    });
    let mut work = library.work();
    until_rest(&mut work).await;
    library.models.wait_for(4).await;

    assert_eq!(4, library.models.asked().len());
    assert_eq!(None, library.task().await, "the title waits");
    let task = library
        .task_in(SignedDuration::from_hours(2))
        .await
        .expect("it is due again");
    assert_eq!(1, task.failures);
    assert_eq!(Vec::<String>::new(), film.subtitles());

    library.models.answers_with(|_asked| None);
    library.end_waits().await;
    until_rest(&mut work).await;
    assert_eq!(5, library.models.asked().len(), "three of four were kept");
    assert_eq!(["cider.es.srt"], *film.subtitles());
}

#[tokio::test]
async fn a_title_that_fails_waits_and_the_next_goes_on() {
    let library = Library::new().await;
    let broken = library.film("Harbor Lights", 20).await;
    std::fs::remove_file(broken.answer_file("srt.out")).expect("its text does not come out");
    let film = library.film("Paper Lanterns", 10).await;
    library.choose(&[Spanish]).await;

    until_rest(&mut library.work()).await;

    assert_eq!(["cider.es.srt"], *film.subtitles());
    assert_eq!(
        [None, Some((broken.video(), 1))],
        [
            library.due_for_spanish(SignedDuration::from_mins(59)).await,
            library.due_for_spanish(SignedDuration::from_mins(61)).await,
        ],
        "the broken one waits for an hour",
    );
}

#[tokio::test]
async fn a_title_that_alone_draws_a_500_is_charged_and_the_rest_are_made() {
    let library = Library::new().await;
    let heavy = library.film("Harbor Lights", 20).await;
    heavy.says(&["A storm no model can bear."]);
    let film = library.film("Paper Lanterns", 10).await;
    library.choose(&[Spanish]).await;
    library.models.answers_with(|asked| {
        asked
            .prompt
            .contains("no model can bear")
            .then(|| ResponseTemplate::new(500))
    });
    let mut work = library.work();
    let _frozen = freeze_clock();

    until_rest(&mut work).await;
    tokio::time::advance(Duration::from_mins(1)).await;
    until_rest(&mut work).await;
    assert_eq!(
        (Vec::<String>::new(), 0),
        (film.subtitles(), library.models.asked_for(SAMPLE).len()),
        "two failures are still the address's",
    );
    tokio::time::advance(Duration::from_mins(2)).await;
    until_rest(&mut work).await;

    assert_eq!(1, library.models.asked_for(SAMPLE).len());
    assert_eq!(
        (vec!["cider.es.srt".to_owned()], Vec::new()),
        (film.subtitles(), heavy.subtitles()),
    );
    assert_eq!(
        Some(SubtitleModelsView::Answering),
        library.view(&work).await.models,
    );
    assert_eq!(
        Some((heavy.video(), 1)),
        library.due_for_spanish(SignedDuration::from_mins(61)).await,
    );
}

#[tokio::test]
async fn a_subtitle_that_came_meanwhile_is_left_alone() {
    let library = Library::new().await;
    let film = library.film("Harbor Lights", 10).await;
    library.choose(&[Spanish]).await;
    let mut work = library.work();
    rounds_until(&mut work, || !library.models.asked().is_empty()).await;
    film.puts("es.srt", "somebody else's");

    until_rest(&mut work).await;

    assert_eq!(["es.srt"], *film.subtitles());
    assert_eq!("somebody else's", film.read("es.srt"));
}

#[tokio::test]
async fn a_film_replaced_while_its_last_language_was_made_is_looked_at_again_and_the_next_title_goes_on()
 {
    let library = Library::new().await;
    let film = library.film("Harbor Lights", 20).await;
    let next = library.film("Paper Lanterns", 10).await;
    library.choose(&[Spanish]).await;
    let mut work = library.work();
    rounds_until(&mut work, || !library.models.asked().is_empty()).await;

    std::fs::write(&film.path, "another cut of the film").expect("another copy");
    film.says(&["A line of the other cut."]);
    until_rest(&mut work).await;

    assert!(
        film.read("cider.es.srt")
            .contains("A LINE OF THE OTHER CUT."),
        "the subtitle is of the film that is there",
    );
    assert_eq!(["cider.es.srt"], *next.subtitles());
    assert_eq!(3, library.models.asked().len());
}

#[tokio::test]
async fn sound_is_heard_only_with_a_listening_model() {
    let library = Library::new().await;
    let film = library.film("Harbor Lights", 10).await;
    film.lists(&[PICTURE, ENGLISH_SOUND]);
    film.answers("mp3.out", "the sound of the film");
    library.choose(&[English, Spanish]).await;
    let mut work = library.work();
    until_rest(&mut work).await;
    assert_eq!(Vec::<Asked>::new(), library.models.asked());

    library
        .store(SubtitleChoices {
            listening_model: Some(LISTENING_MODEL.to_owned()),
            ..library.choices(&[English, Spanish])
        })
        .await;
    until_rest(&mut work).await;

    let asked = library.models.asked();
    assert!(
        asked[0].body.contains(LISTENING_MODEL) && asked[0].body.contains("the sound of the film"),
        "the sound goes out first",
    );
    assert_eq!(2, asked.len(), "a hearing and one piece");
    assert!(
        film.read("cider.en.srt").contains("Who left the lamp on?"),
        "the English itself needs no translation",
    );
    assert!(film.read("cider.es.srt").contains("WHO LEFT THE LAMP ON?"));
}

#[tokio::test]
async fn more_rows_than_a_subtitle_has_charge_their_title() {
    let log = crate::acquire::shared::test::capture();
    let library = Library::new().await;
    let film = library.film("Lanterns Without End", 10).await;
    film.lists(&[PICTURE, ENGLISH_SOUND]);
    film.answers("mp3.out", "the sound of the film");
    library
        .store(SubtitleChoices {
            listening_model: Some(LISTENING_MODEL.to_owned()),
            ..library.choices(&[English])
        })
        .await;
    library.models.answers_with(|_asked| {
        let segments: Vec<Value> = (0..20_001)
            .map(|at| json!({"start": at, "end": at + 1, "text": "Yes."}))
            .collect();
        Some(ResponseTemplate::new(200).set_body_json(json!({"segments": segments})))
    });

    until_rest(&mut library.work()).await;

    assert_eq!(Vec::<String>::new(), film.subtitles());
    assert_eq!(None, library.task().await, "the title waits");
    assert!(
        log.has_line_with(&[
            "Lanterns Without End",
            "more than 20000 rows",
            "could not be made",
        ]),
        "the log says why",
    );
}

#[tokio::test]
async fn a_documentary_is_translated_without_a_cast() {
    let tmdb = tmdb(200, &json!({"cast": []})).await;
    let library = Library::new().await.with_tmdb(tmdb.provider());
    let film = library.film("Harbor Lights", 10).await;
    library.choose(&[Spanish]).await;

    until_rest(&mut library.work()).await;

    assert_eq!(["cider.es.srt"], *film.subtitles());
    assert_eq!(
        [0, 0, 1],
        [STORY, SPEAKERS, TRANSLATION].map(|kind| library.models.asked_for(kind).len()),
    );
}

#[tokio::test]
async fn two_characters_are_read_of_before_a_word_is_translated() {
    let tmdb = tmdb(200, &ada_and_ben()).await;
    let library = Library::new().await.with_tmdb(tmdb.provider());
    let film = library.film("Harbor Lights", 10).await;
    library.choose(&[Spanish]).await;

    until_rest(&mut library.work()).await;

    assert_eq!(["cider.es.srt"], *film.subtitles());
    let asked = library.models.asked();
    let kinds: Vec<_> = asked
        .iter()
        .filter_map(|asked| {
            [STORY, SPEAKERS, TRANSLATION]
                .into_iter()
                .find(|kind| asked.prompt.contains(kind))
        })
        .collect();
    assert_eq!(vec![STORY, SPEAKERS, TRANSLATION], kinds);
    assert!(
        asked[0]
            .prompt
            .starts_with("Harbor Lights (2020). A keeper looks for his brother."),
        "the title is told with its year and what it is about: {}",
        asked[0].prompt,
    );
}

#[tokio::test]
async fn a_language_ticked_while_the_english_is_read_has_the_characters_too() {
    let tmdb = tmdb(200, &ada_and_ben()).await;
    let library = Library::new().await.with_tmdb(tmdb.provider());
    let film = library.film("Harbor Lights", 10).await;
    film.lists(&[PICTURE, ENGLISH_SOUND]);
    film.answers("mp3.out", "the sound of the film");
    let choices = |languages: &[SubtitleLanguage]| SubtitleChoices {
        listening_model: Some(LISTENING_MODEL.to_owned()),
        ..library.choices(languages)
    };
    library.store(choices(&[English])).await;
    let mut work = library.work();
    rounds_until(&mut work, || library.models.asked().len() == 1).await;

    library.store(choices(&[English, Spanish])).await;
    until_rest(&mut work).await;

    assert_eq!(["cider.en.srt", "cider.es.srt"], *film.subtitles());
    assert_eq!(1, library.models.asked_for(STORY).len());
}

#[tokio::test]
async fn a_silent_tmdb_holds_everything_opens_no_film_and_charges_no_title() {
    let tmdb = tmdb(503, &json!({})).await;
    let library = Library::new().await.with_tmdb(tmdb.provider());
    let film = library.film("Harbor Lights", 10).await;
    film.answers("asked", "");
    library.choose(&[Spanish]).await;
    let mut work = library.work();

    until_rest(&mut work).await;

    let asked = std::fs::read_to_string(film.answer_file("asked")).expect("the questions");
    assert!(
        asked.contains("json") && !asked.contains("pipe:1"),
        "the film is looked at but its text is not taken out: {asked}",
    );
    assert_eq!(Vec::<Asked>::new(), library.models.asked());
    assert_eq!(
        None,
        library.view(&work).await.models,
        "nothing is said of the models",
    );
    assert_eq!(
        Some(0),
        library.task().await.map(|task| task.failures),
        "no title is charged",
    );

    let asked_of_tmdb = tmdb.requests().await;
    until_rest(&mut work).await;
    assert_eq!(asked_of_tmdb, tmdb.requests().await, "TMDB is waited for");
}

#[tokio::test]
async fn a_refused_tmdb_key_costs_only_the_cast() {
    let tmdb = tmdb(401, &json!({})).await;
    let library = Library::new().await.with_tmdb(tmdb.provider());
    let film = library.film("Harbor Lights", 10).await;
    library.choose(&[Spanish]).await;

    until_rest(&mut library.work()).await;

    assert_eq!(["cider.es.srt"], *film.subtitles());
}

#[tokio::test]
async fn the_log_tells_what_a_subtitle_was_made_of_and_which_rows_to_look_at() {
    let log = crate::acquire::shared::test::capture();
    let library = Library::new().await;
    let film = library.film("Lanterns In The Log", 10).await;
    film.says(&["There were 42 boats in the harbor.", "The keeper did."]);
    library.choose(&[Spanish]).await;
    library.models.answers_with(|asked| {
        asked
            .prompt
            .contains("42 boats")
            .then(|| completion(&json!({"1": "Una casa junto al mar.", "2": "El guarda."})))
    });
    // A start in between forgets nothing of it.
    rounds_until(&mut library.work(), || !library.models.asked().is_empty()).await;
    library.models.answers_with(|_asked| None);

    until_rest(&mut library.work()).await;

    assert!(
        log.has_line_with(&[
            "Lanterns In The Log",
            "Spanish",
            "1 lost its number",
            "look wrong",
        ]),
        "the doubtful row and why",
    );
    assert!(
        log.has_line_with(&[
            "Lanterns In The Log",
            "Spanish",
            "track",
            "rows=2",
            "minutes=",
            "a subtitle is made",
        ]),
        "what was made, of what and how long it took",
    );
}

#[tokio::test]
async fn saved_work_that_does_not_read_starts_over() {
    let library = Library::new().await;
    let film = library.film("Harbor Lights", 10).await;
    library.choose(&[Spanish]).await;
    let mut work = library.work();
    rounds_until(&mut work, || !library.models.asked().is_empty()).await;
    let task = library.task().await.expect("the title is begun");
    library
        .storage
        .subtitle_work()
        .save_script(task.id, "{}")
        .await
        .expect("the script is stored");

    until_rest(&mut work).await;

    assert_eq!(["cider.es.srt"], *film.subtitles());
    assert_eq!(2, library.models.asked().len());
}

impl Library {
    async fn due_for_spanish(&self, later: SignedDuration) -> Option<(Video, u32)> {
        self.storage
            .subtitle_work()
            .next(Timestamp::now() + later, &[Spanish].into(), true)
            .await
            .expect("the next title reads")
            .map(|task| (task.video, task.failures))
    }

    // As a save of another address does.
    async fn end_waits(&self) {
        self.store(SubtitleChoices {
            translating_model: Some("another".to_owned()),
            ..self.choices(&[Spanish])
        })
        .await;
    }
}

fn ada_and_ben() -> Value {
    json!({"cast": [
        {"character": "Ada", "gender": 1, "order": 0},
        {"character": "Ben", "gender": 2, "order": 1},
    ]})
}

struct Tmdb(MockServer);

// One that answers every question with `status` and `body`.
async fn tmdb(status: u16, body: &Value) -> Tmdb {
    let server = MockServer::start().await;
    Mock::given(path_regex("^/3/movie/[0-9]+/credits$"))
        .respond_with(ResponseTemplate::new(status).set_body_json(body))
        .mount(&server)
        .await;
    Tmdb(server)
}

impl Tmdb {
    fn provider(&self) -> Arc<TmdbProvider> {
        let base = BaseUrl::parse(&format!("{}/3/", self.0.uri())).expect("an address");
        let images = Url::parse("https://img.test/").expect("an address");
        TmdbConfig::new("test-key".to_owned())
            .map(|config| config.with_base_urls(base, images))
            .and_then(TmdbProvider::create)
            .map(Arc::new)
            .expect("the provider builds")
    }

    async fn requests(&self) -> usize {
        self.0
            .received_requests()
            .await
            .expect("requests are recorded")
            .len()
    }
}
