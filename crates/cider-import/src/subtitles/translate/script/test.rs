use std::error::Error as _;

use cider_core::SubtitleLanguage;
use cider_models::ModelError;

use crate::subtitles::translate::TranslateError;
use crate::subtitles::translate::cast::Cast;
use crate::subtitles::translate::scripted::{self, Scripted};

use super::{Script, read};

#[tokio::test]
async fn a_long_film_is_read_in_parts_each_with_the_story_so_far() {
    // The first two rows fill a part to its last character.
    let texts = ["a".repeat(11_999), "b".repeat(12_000), "c".repeat(10)];
    let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
    let mut script = Script::new(scripted::rows(&texts), scripted::cast());
    let model = Scripted::new(|question, turn| {
        Ok(if scripted::is_about_the_story(question) {
            scripted::story(&format!("{turn}{}", "x".repeat(1_000)), &[])
        } else {
            scripted::texts(question, |_row| "Mara > Tom".to_owned())
        })
    });
    scripted::read_whole(&model, &mut script, 4).await;

    let prompts = model.prompts();
    let story_so_far = |part: usize| format!("{part}{}", "x".repeat(899));
    let opening = "Harbor Lights (2020). A keeper and her brother look after a lighthouse.\n\
                   The characters: Mara (woman), Tom (man), Captain Vale (man), The Voice (?).\n";
    assert!(
        prompts[0].starts_with(&format!(
            "{opening}\nThe English subtitles, part 1 of 2; names in square brackets tell who \
             speaks:\n\n{}\n{}\n\nAnswer as JSON.",
            texts[0], texts[1],
        )),
        "the first part has no story yet",
    );
    assert!(
        prompts[1].starts_with(&format!(
            "{opening}What happened so far: {}\n\nThe English subtitles, part 2 of 2; names in \
             square brackets tell who speaks:\n\n{}\n\nAnswer as JSON.",
            story_so_far(0),
            texts[2],
        )),
        "the second part has the story of the first, cut to 900 characters",
    );
    assert!(
        prompts[2].starts_with(&format!(
            "The text is the dialogue of Harbor Lights (2020), one subtitle a row. {}\n",
            story_so_far(0),
        )),
        "the speakers are asked for with the story up to the end of their part",
    );
    assert_eq!(3, prompts.len(), "each question goes out once");
}

#[tokio::test]
async fn who_speaks_is_asked_with_the_story_of_the_part_the_piece_begins_in() {
    // Parts of 41 rows, pieces of 40: the second piece begins in the last row of the first part.
    let texts = vec![format!("{}.", "a".repeat(570)); 160];
    let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
    let mut script = Script::new(scripted::rows(&texts), scripted::cast());
    let model = Scripted::new(|question, turn| {
        Ok(if scripted::is_about_the_story(question) {
            scripted::story(&format!("Story {turn}."), &[])
        } else {
            scripted::texts(question, |_row| "Mara > Tom".to_owned())
        })
    });
    scripted::read_whole(&model, &mut script, 4).await;

    let stories: Vec<Option<usize>> = model.prompts()[4..]
        .iter()
        .map(|prompt| (0..4).find(|part| prompt.contains(&format!(" Story {part}.\n"))))
        .collect();
    assert_eq!(
        vec![Some(0), Some(0), Some(1), Some(2)],
        stories,
        "the pieces from row 1, 41, 81 and 121; the last part's story is nobody's",
    );
}

#[tokio::test]
async fn what_an_answer_says_is_no_place_of_the_next_request() {
    let texts = vec!["Look."; 80];
    let mut script = Script::new(scripted::rows(&texts), scripted::cast());
    let model = Scripted::new(|question, _turn| {
        Ok(if scripted::is_about_the_story(question) {
            scripted::story("They read {cast}{rows}.", &[])
        } else {
            scripted::texts(question, |_row| "{rows} > {after}".to_owned())
        })
    });
    scripted::read_whole(&model, &mut script, 1).await;

    let second_piece = &model.prompts()[2];
    assert!(
        second_piece.contains(" They read {cast}{rows}.\n")
            && second_piece.contains("Look.  ({rows} > {after})\n"),
        "both stand as they were answered: {second_piece}",
    );
    assert_eq!(1, second_piece.matches("41|Look.").count());
}

#[tokio::test]
async fn an_answer_brings_no_more_than_was_asked_for() {
    let mut script = Script::new(scripted::rows(&["Look."]), scripted::cast());
    let strangers: Vec<String> = (0..1_000).map(|one| format!("Stranger {one}")).collect();
    let mut pairs: Vec<_> = strangers
        .iter()
        .map(|one| (one.as_str(), "Tom", "polite"))
        .collect();
    pairs.push(("Mara", "Tom", "familiar"));
    let answer = scripted::story(&"long ".repeat(10_000), &pairs);
    let model = Scripted::new(move |_question, _turn| Ok(answer.clone()));

    let learned = read(&model, &scripted::about(), &script, &script.unread(1)[0])
        .await
        .expect("the answer has the form");
    script.learn(learned);

    let stored = serde_json::to_string(&script).expect("a script is stored as JSON");
    assert!(
        stored.len() < 2_000 && !stored.contains("Stranger") && stored.contains("familiar"),
        "{} bytes are stored: {stored:.2000}",
        stored.len(),
    );
}

#[tokio::test]
async fn an_answer_is_quoted_in_no_error() {
    const SAID: &str = "A LINE THE MODEL WROTE";
    let script = Script::new(scripted::rows(&["Look."]), scripted::cast());
    for answer in [
        scripted::story("They meet.", &[("Mara", "Tom", SAID)]),
        format!("\"{SAID}\""),
        format!("{{\"{SAID}\": 1}}"),
    ] {
        let model = Scripted::new(move |_question, _turn| Ok(answer.clone()));
        let error = read(&model, &scripted::about(), &script, &script.unread(1)[0])
            .await
            .expect_err("no answer has the form");
        let cause = error.source().expect("the cause is kept");
        assert!(
            !format!("{error} {error:?} {cause}").contains(SAID),
            "{error}: {cause}",
        );
    }
}

#[tokio::test]
async fn a_story_without_its_form_is_asked_for_once_more() {
    let script = Script::new(scripted::rows(&["Look."]), scripted::cast());
    let part = &script.unread(1)[0];
    let no_story = || Ok("{\"story\": \"They".to_owned());

    let model = Scripted::new(move |_question, turn| {
        if turn == 0 {
            no_story()
        } else {
            Ok(scripted::story("They meet.", &[]))
        }
    });
    read(&model, &scripted::about(), &script, part)
        .await
        .expect("the second answer has the form");

    let model = Scripted::new(move |_question, _turn| no_story());
    let error = read(&model, &scripted::about(), &script, part)
        .await
        .expect_err("no answer has the form");
    assert!(matches!(error, TranslateError::Story(_)), "{error:?}");
    assert_eq!(2, model.asked().len());

    let model = Scripted::new(|_question, _turn| Err(ModelError::CutOff));
    let error = read(&model, &scripted::about(), &script, part)
        .await
        .expect_err("no answer has an end");
    assert!(
        matches!(error, TranslateError::Model(ModelError::CutOff)),
        "{error:?}"
    );
    assert_eq!(2, model.asked().len());
}

#[tokio::test]
async fn the_first_form_two_people_are_given_holds_both_ways() {
    let long = "a".repeat(24_000);
    let texts = ["Look.", "Where?", &long];
    let mut script = Script::new(scripted::rows(&texts), scripted::cast());
    let model = Scripted::new(|question, turn| {
        Ok(if scripted::is_about_the_story(question) {
            let form = if turn == 0 { "familiar" } else { "polite" };
            scripted::story("They meet.", &[("Mara", "Tom", form), ("Tom", "Tom", form)])
        } else {
            scripted::texts(question, |row| {
                if row == "1" {
                    "Mara > Tom"
                } else {
                    "Tom > Mara"
                }
                .to_owned()
            })
        })
    });
    scripted::read_whole(&model, &mut script, 4).await;
    assert_eq!(
        vec![
            "a woman speaks to a man, informal, with tú",
            "a man speaks to a woman, informal, with tú",
            "a man speaks to a woman, informal, with tú",
        ],
        notes(&script, SubtitleLanguage::Spanish).await,
    );
}

#[tokio::test]
async fn both_directions_told_keep_their_own_form() {
    let script = scripted::known(
        &["Look.", "Where?"],
        &[
            ("Mara", "Tom", "polite"),
            ("Mara", "Tom", "familiar"),
            ("Tom", "Mara", "polite"),
        ],
        &["Mara > Tom", "Tom > Mara"],
    )
    .await;
    assert_eq!(
        vec![
            "a woman speaks to a man, informal, with du",
            "a man speaks to a woman, formal, with Sie",
        ],
        notes(&script, SubtitleLanguage::German).await,
        "of two forms in one answer the last one counts",
    );
}

#[tokio::test]
async fn the_form_everybody_uses_with_one_person_stands_in_for_a_pair_never_told() {
    let script = scripted::known(
        &["One.", "Two.", "Three.", "Four."],
        &[
            ("Mara", "Captain Vale", "polite"),
            ("Captain Vale", "The Voice", "polite"),
            ("Mara", "The Voice", "familiar"),
        ],
        &[
            "Tom > Captain Vale",
            "Captain Vale > Tom",
            "Tom > Mara",
            "unknown > Captain Vale",
        ],
    )
    .await;
    assert_eq!(
        vec![
            "a man speaks to a man, formal, with Вие",
            "a man speaks to a man, formal, with Вие",
            "a man speaks to a woman",
            "to a man, formal, with Вие",
        ],
        notes(&script, SubtitleLanguage::Bulgarian).await,
        "everybody is polite to the captain, and not everybody the same to Mara",
    );
}

#[tokio::test]
async fn a_row_that_says_sir_is_polite() {
    let script = scripted::known(
        &[
            "Yes, Sir!",
            "Siren.",
            "My  lord, look.",
            "- Your Honour?\n- What?",
            "Ma'am.",
        ],
        &[("Mara", "Tom", "familiar")],
        &[
            "unknown > unknown",
            "Mara > Captain Vale",
            "The Voice > The Voice",
            "The Voice > Tom / Tom > The Voice",
            "Mara > Tom",
        ],
    )
    .await;
    assert_eq!(
        vec![
            "formal, with usted",
            "a woman speaks to a man, informal, with tú",
            "formal, with usted",
            "to a man, informal, with tú",
            "a man speaks, informal, with tú",
            "a woman speaks to a man, informal, with tú",
        ],
        notes(&script, SubtitleLanguage::Spanish).await,
        "a form that is told goes before the words of the row",
    );
}

#[tokio::test]
async fn several_listeners_get_no_form() {
    let script = scripted::known(
        &["Sir, all of you.", "Look.", "Hm.", "- Sir?\n- Me?"],
        &[("Mara", "Tom", "polite")],
        &[
            "Mara > several",
            "unknown > several",
            "nobody",
            "Mara > Tom",
        ],
    )
    .await;
    assert_eq!(
        vec![
            "a woman speaks to several people",
            "to several people",
            "",
            "",
            "",
        ],
        notes(&script, SubtitleLanguage::German).await,
        "an answer for one speaker says nothing of a row with two",
    );
}

#[tokio::test]
async fn a_documentary_asks_only_for_its_translation() {
    let script = scripted::documentary(&["This is the lamp, sir."]);
    assert!(script.unread(4).is_empty(), "there is nobody to ask about");
    let model = Scripted::with_texts(|_line, _turn| "Esta es la lámpara, señor.".to_owned());
    scripted::translated(&model, &script, SubtitleLanguage::Spanish).await;
    let prompts = model.prompts();
    assert_eq!(1, prompts.len());
    assert!(
        prompts[0].contains("\nThe text is film dialogue.\nProduce only"),
        "no notes are told of: {}",
        prompts[0],
    );
    assert_eq!(
        vec!["1|This is the lamp, sir."],
        scripted::listed(&prompts[0]),
    );
}

#[tokio::test]
async fn speakers_are_asked_in_strands_and_a_strand_s_first_piece_stands_alone() {
    // Ten pieces of forty rows, the last of twenty: strands of three, three, three and one.
    let texts: Vec<String> = (1..=380).map(|row| format!("Row {row}.")).collect();
    let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
    let mut script = Script::new(scripted::rows(&texts), scripted::cast());
    let model = Scripted::new(|question, _turn| {
        Ok(if scripted::is_about_the_story(question) {
            scripted::story("They count.", &[])
        } else {
            scripted::texts(question, |row| format!("Mara > {row}"))
        })
    });
    let mut rounds = Vec::new();
    loop {
        let parts = script.unread(4);
        if parts.is_empty() {
            break;
        }
        rounds.push(parts.len());
        let mut learned = Vec::new();
        for part in &parts {
            learned.push(read(&model, &scripted::about(), &script, part).await);
        }
        for learned in learned {
            script.learn(learned.expect("each part is read"));
        }
    }
    assert_eq!(vec![1, 4, 3, 3], rounds, "the story first, then strands");

    let prompts = model.prompts();
    let firsts: Vec<&str> = prompts[1..]
        .iter()
        .map(|prompt| scripted::listed(prompt)[0])
        .collect();
    assert_eq!(
        vec![
            "1|Row 1.",
            "121|Row 121.",
            "241|Row 241.",
            "361|Row 361.",
            "41|Row 41.",
            "161|Row 161.",
            "281|Row 281.",
            "81|Row 81.",
            "201|Row 201.",
            "321|Row 321.",
        ],
        firsts,
    );
    for question in &model.asked()[1..] {
        let listed: Vec<&str> = scripted::listed(&question.prompt)
            .into_iter()
            .filter_map(|row| Some(row.split_once('|')?.0))
            .collect();
        assert_eq!(
            listed,
            scripted::keys(question),
            "the rows are answered in their order, past row 100 too",
        );
    }
    for prompt in &prompts[1..=4] {
        assert!(!prompt.contains("The rows just before"), "{prompt}");
    }
    let before: Vec<String> = (29..=40)
        .map(|row| format!("Row {row}.  (Mara > {row})\n"))
        .collect();
    assert!(
        prompts[5].contains(&format!(
            "The rows just before, with who speaks to whom:\n{}The rows after, only for the \
             sense: Row 81. Row 82. Row 83. Row 84. Row 85. Row 86.\n\nSay for every row",
            before.concat(),
        )),
        "{}",
        prompts[5],
    );
    assert!(
        !prompts[4].contains("The rows after"),
        "nothing comes after the last piece",
    );
}

#[tokio::test]
async fn the_same_answers_give_the_same_script_whatever_goes_out_at_a_time() {
    let texts: Vec<String> = (1..=300).map(|row| format!("Row {row}.")).collect();
    let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
    let mut scripts = Vec::new();
    for at_once in [1, 3, 4, 100] {
        let mut script = Script::new(scripted::rows(&texts), scripted::cast());
        let model = Scripted::new(|question, _turn| {
            Ok(if scripted::is_about_the_story(question) {
                scripted::story("They count.", &[("Mara", "Tom", "polite")])
            } else {
                scripted::texts(question, |row| format!("Mara > Tom {row}"))
            })
        });
        scripted::read_whole(&model, &mut script, at_once).await;
        scripts.push(script);
    }
    assert!(
        scripts.iter().all(|script| *script == scripts[0]),
        "every script is the one read piece by piece",
    );
    let stored = serde_json::to_string(&scripts[0]).expect("a script serializes");
    assert_eq!(
        scripts[0],
        serde_json::from_str::<Script>(&stored).expect("a script deserializes"),
    );
}

#[tokio::test]
async fn speakers_that_never_come_name_the_rows() {
    let texts: Vec<String> = (1..=8).map(|row| format!("Row {row}.")).collect();
    let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
    let mut script = Script::new(scripted::rows(&texts), scripted::cast());
    let model = Scripted::new(|question, _turn| {
        Ok(if scripted::is_about_the_story(question) {
            scripted::story("They count.", &[])
        } else {
            scripted::texts(question, |row| {
                if row == "6" { "" } else { "Mara > Tom" }.to_owned()
            })
        })
    });
    let story = &script.unread(1)[0];
    let learned = read(&model, &scripted::about(), &script, story).await;
    script.learn(learned.expect("the story is read"));
    let speakers = &script.unread(1)[0];
    let error = read(&model, &scripted::about(), &script, speakers)
        .await
        .expect_err("one row never has its speakers");
    assert!(
        matches!(&error, TranslateError::Form { first, last } if first == "5" && last == "8"),
        "{error:?}",
    );
}

#[test]
fn the_english_itself_needs_no_model() {
    let script = Script::new(
        scripted::rows(&[
            "[Mara] When the lamp",
            "went out,\nwe slept.",
            "[thunder]",
            "- Who?\n- Tom, and the captain, and all of the others.",
        ]),
        Cast::new(Vec::new()),
    );
    assert_eq!(3, script.lines());
    assert_eq!(
        "1\n00:00:00,000 --> 00:00:02,920\nWhen the lamp\n\n\
         2\n00:00:03,000 --> 00:00:07,000\nwent out, we slept.\n\n\
         3\n00:00:09,000 --> 00:00:13,000\n- Who?\n- Tom, and the captain, and all of the \
         others.\n",
        script.english(),
    );
}

// What the request for a translation says of each of its lines, without the brackets.
async fn notes(script: &Script, language: SubtitleLanguage) -> Vec<String> {
    let model = Scripted::with_texts(|line, _turn| line.to_owned());
    scripted::translated(&model, script, language).await;
    scripted::listed(&model.prompts()[0])
        .into_iter()
        .map(|line| {
            let (_key, line) = line.split_once('|').expect("a line has its key");
            line.strip_prefix('[')
                .and_then(|line| line.split_once("] "))
                .map_or_else(String::new, |(note, _english)| note.to_owned())
        })
        .collect()
}
