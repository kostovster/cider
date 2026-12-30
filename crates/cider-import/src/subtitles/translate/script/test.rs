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
            story_so_far(1),
        )),
        "the speakers are asked for with the whole story",
    );
    assert_eq!(3, prompts.len(), "each question goes out once");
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
