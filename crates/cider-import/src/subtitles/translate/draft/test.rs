use cider_core::SubtitleLanguage;
use cider_models::{ModelError, Question};

use crate::subtitles::translate::TranslateError;
use crate::subtitles::translate::scripted::{self, Scripted};

use super::{Draft, Script, say};

const SHORTER: &str = "on screen too briefly";
const NO_FORM: &str = "no JSON at all";

// What is asked for the two rows of the first test below, word for word.
const STORY_PROMPT: &str = "\
    Harbor Lights (2020). A keeper and her brother look after a lighthouse.\n\
    The characters: Mara (woman), Tom (man), Captain Vale (man), The Voice (?).\n\
    \n\
    The English subtitles, part 1 of 1; names in square brackets tell who speaks:\n\
    \n\
    [Mara] Where is / the lamp?\n\
    - On the pier. / - [sighs] Thanks.\n\
    \n\
    Answer as JSON. story: what has happened from the beginning to the end of this part, in \
    at most five sentences. pairs: the characters who talk to each other in this part, the \
    most important first, at most 20 pairs, and whether they would use the familiar form of \
    address (family, friends, lovers, criminals among themselves, a master to his people) or \
    the polite one (servants to their masters, soldiers to officers, strangers, officials), \
    as in French tu and vous.";
const STORY_SCHEMA: &str = r#"{"type":"object","properties":{"story":{"type":"string"},"pairs":{"type":"array","maxItems":20,"items":{"type":"object","properties":{"one":{"enum":["Mara","Tom","Captain Vale","The Voice"]},"to":{"enum":["Mara","Tom","Captain Vale","The Voice"]},"form":{"enum":["familiar","polite"]}},"required":["one","to","form"],"additionalProperties":false}}},"required":["story","pairs"],"additionalProperties":false}"#;
const SPEAKERS_PROMPT: &str = "\
    The text is the dialogue of Harbor Lights (2020), one subtitle a row. A lamp is lost.\n\
    The characters: Mara (woman), Tom (man), Captain Vale (man), The Voice (?).\n\
    \n\
    Say for every row who speaks and to whom, as 'speaker > listener', with the names \
    exactly as in the list above; 'several' when more than one person is spoken to, \
    'unknown' when it cannot be told or the person is not in the list. In a row with two \
    speakers write both, with ' / ' between them. Names in square brackets tell who speaks; \
    a name spoken in a row is usually the listener; questions and answers go to and fro.\n\
    \n\
    1|[Mara] Where is / the lamp?\n\
    2|- On the pier. / - [sighs] Thanks.";
const SPEAKERS_SCHEMA: &str = r#"{"type":"object","properties":{"1":{"type":"string","maxLength":90},"2":{"type":"string","maxLength":90}},"required":["1","2"],"additionalProperties":false}"#;
const TRANSLATE_PROMPT: &str = "\
    You are a professional English (en) to Bulgarian (bg-BG) translator. Your goal is to \
    accurately convey the meaning and nuances of the original English text while adhering to \
    Bulgarian grammar, vocabulary, and cultural sensitivities.\n\
    The text is film dialogue. In square brackets before some lines stands who speaks to \
    whom, and the form of address between them; the brackets are not translated.\n\
    Produce only the Bulgarian translation, every line under its own number, without any \
    additional explanations or commentary. Please translate the following English text into \
    Bulgarian:\n\
    \n\
    \n\
    1|[a woman speaks to a man, informal, with ти] Where is the lamp?\n\
    2a|[a man speaks to a woman, informal, with ти] On the pier.\n\
    2b|[a woman speaks to several people] Thanks.";
const TRANSLATE_SCHEMA: &str = r#"{"type":"object","properties":{"1":{"type":"string"},"2a":{"type":"string"},"2b":{"type":"string"}},"required":["1","2a","2b"],"additionalProperties":false}"#;
const SHORTEN_PROMPT: &str = "\
    You are a professional English (en) to Bulgarian (bg-BG) translator. Your goal is to \
    accurately convey the meaning and nuances of the original English text while adhering to \
    Bulgarian grammar, vocabulary, and cultural sensitivities.\n\
    These Bulgarian subtitles are on screen too briefly to be read. Write each again in \
    Bulgarian within the given number of characters: the same meaning, natural, only what \
    the viewer does not miss left out. Number | at most | English | Bulgarian:\n\
    \n\
    1 | 64 | Where is the lamp? | Къде ли може да е нашата стара лампа, която винаги \
    стоеше на прозореца горе?";
const SHORTEN_SCHEMA: &str = r#"{"type":"object","properties":{"1":{"type":"string"}},"required":["1"],"additionalProperties":false}"#;

#[tokio::test]
async fn the_requests_are_the_proven_ones() {
    let texts = [
        "[Mara] Where is\nthe lamp?",
        "- On the pier.\n- [sighs] Thanks.",
    ];
    let mut script = Script::new(scripted::rows(&texts), scripted::cast());
    let model = Scripted::new(|question, _turn| {
        Ok(if scripted::is_about_the_story(question) {
            scripted::story("A lamp is lost.", &[("Mara", "Tom", "familiar")])
        } else if question.prompt.contains(SHORTER) {
            scripted::texts(question, |_line| {
                "Къде може да е нашата стара лампа от прозореца?".to_owned()
            })
        } else if question.prompt.contains("translate") {
            scripted::texts(question, |line| {
                match line {
                    "1" => "Къде ли може да е нашата стара лампа, която винаги стоеше на прозореца горе?",
                    "2a" => "На кея.",
                    _ => "Благодаря.",
                }
                .to_owned()
            })
        } else {
            scripted::texts(question, |row| {
                match row {
                    "1" => "Mara > Tom",
                    _ => "Tom > Mara / Mara > several",
                }
                .to_owned()
            })
        })
    });
    scripted::read_whole(&model, &mut script, 4).await;
    let (draft, doubts) = scripted::translated(&model, &script, SubtitleLanguage::Bulgarian).await;

    let asked: Vec<(String, String, u32)> = model
        .asked()
        .into_iter()
        .map(|question| {
            let schema = serde_json::to_string(&question.form).expect("a form serializes");
            (question.prompt, schema, question.answer_tokens)
        })
        .collect();
    let expected = [
        (STORY_PROMPT, STORY_SCHEMA, 3_000),
        (SPEAKERS_PROMPT, SPEAKERS_SCHEMA, 600),
        (TRANSLATE_PROMPT, TRANSLATE_SCHEMA, 600),
        (SHORTEN_PROMPT, SHORTEN_SCHEMA, 600),
    ]
    .map(|(prompt, schema, tokens)| (prompt.to_owned(), schema.to_owned(), tokens));
    for (expected, asked) in expected.iter().zip(&asked) {
        assert_eq!(expected, asked);
    }
    assert_eq!(expected.len(), asked.len(), "nothing else is asked");
    assert_eq!([""; 0], doubts[..]);
    assert!(draft.subtitle(&script).is_some(), "the draft is finished");
}

#[tokio::test]
async fn one_sentence_over_three_rows_is_asked_as_one_and_divided_again() {
    let script = scripted::documentary(&["When the old lamp", "went out at last,", "we slept."]);
    let model = Scripted::with_texts(|_line, _turn| {
        "Cuando la vieja lámpara se apagó al fin, dormimos.".to_owned()
    });
    let (draft, _doubts) = scripted::translated(&model, &script, SubtitleLanguage::Spanish).await;
    assert_eq!(
        vec!["1|When the old lamp went out at last, we slept."],
        scripted::listed(&model.prompts()[0]),
    );
    assert_eq!(
        vec!["Cuando la vieja lámpara", "se apagó al fin,", "dormimos."],
        shown(&draft, &script),
    );
}

#[tokio::test]
async fn two_speakers_in_one_row_are_asked_apart_and_put_together() {
    let script = scripted::documentary(&["- Where is it?\n- On the pier, as always.", "Good."]);
    let model = Scripted::with_texts(|line, _turn| {
        match line {
            "1a" => "- ¿Dónde está?",
            "1b" => "[un hombre habla] En el muelle, / - como siempre.",
            _ => "Bien.",
        }
        .to_owned()
    });
    let (draft, _doubts) = scripted::translated(&model, &script, SubtitleLanguage::Spanish).await;
    assert_eq!(
        vec!["1a|Where is it?", "1b|On the pier, as always.", "2|Good."],
        scripted::listed(&model.prompts()[0]),
    );
    assert_eq!(
        vec!["- ¿Dónde está? - En el muelle, como siempre.", "Bien."],
        shown(&draft, &script),
        "brackets, slashes and dashes of the request are no text",
    );
}

#[tokio::test]
async fn a_colon_the_model_puts_before_a_line_is_no_text() {
    for (answered, text) in [
        ("[Mara > Tom]: Por favor.", "Por favor."),
        (": Por favor.", "Por favor."),
        ("- [Mara > Tom]: Por favor.", "Por favor."),
        ("[Mara > Tom]: - Por favor.", "Por favor."),
        ("[Mara > Tom]: Una cosa: ven.", "Una cosa: ven."),
        ("Una cosa: ven.", "Una cosa: ven."),
    ] {
        let script = scripted::documentary(&["If you please."]);
        let model = Scripted::with_texts(move |_line, _turn| answered.to_owned());
        let (draft, _doubts) =
            scripted::translated(&model, &script, SubtitleLanguage::Spanish).await;
        assert_eq!(vec![text], shown(&draft, &script), "{answered}");
    }
}

#[tokio::test]
async fn an_answer_with_a_missing_line_is_asked_again_then_in_halves() {
    let script = counted(16);
    let model = Scripted::new(|question, _turn| {
        let whole = scripted::texts(question, german);
        Ok(if scripted::keys(question).len() < 8 {
            whole
        } else {
            whole.replace("\"5\":", "\"5 \":")
        })
    });
    let (draft, doubts) = scripted::translated(&model, &script, SubtitleLanguage::German).await;
    assert_eq!(vec![16, 16, 8, 8, 4, 4, 8], model.sizes());
    assert_eq!(16, shown(&draft, &script).len());
    assert_eq!([""; 0], doubts[..]);
}

#[tokio::test]
async fn a_sentence_taken_for_one_over_two_lines_is_asked_for_down_to_a_line_alone() {
    let script = counted(7);
    // The whole sentence stands under the first number and every text behind it one number too early.
    let model = Scripted::new(|question, _turn| {
        let lines = scripted::keys(question);
        let has_both = lines.starts_with(&["1".to_owned(), "2".to_owned()]);
        let own = |at: usize| lines.get(at).map_or_else(String::new, |line| german(line));
        Ok(scripted::texts(question, |line| {
            let at = lines.iter().position(|asked| asked == line);
            match at.expect("a line it was asked for") {
                0 if has_both => format!("{} {}", own(0), own(1)),
                at if has_both => own(at + 1),
                at => own(at),
            }
        }))
    });
    let (draft, doubts) = scripted::translated(&model, &script, SubtitleLanguage::German).await;
    assert_eq!(vec![7, 7, 3, 3, 1, 2, 4], model.sizes());
    let each_its_own: Vec<String> = (1..=7).map(|line| german(&line.to_string())).collect();
    assert_eq!(each_its_own, shown(&draft, &script));
    assert_eq!([""; 0], doubts[..]);
}

#[tokio::test]
async fn a_line_without_a_text_even_alone_is_named_and_ends_the_asking() {
    let script = counted(16);
    let model = Scripted::new(|question, _turn| {
        Ok(scripted::texts(question, |line| {
            if line == "5" {
                " ".to_owned()
            } else {
                german(line)
            }
        }))
    });
    let draft = Draft::new(SubtitleLanguage::German);
    let error = say(
        &model,
        &script,
        SubtitleLanguage::German,
        &draft.missing(&script)[0],
    )
    .await
    .expect_err("one line never comes");
    assert!(
        matches!(&error, TranslateError::Form { line } if line == "5"),
        "{error:?}",
    );
    assert_eq!(
        vec![16, 16, 8, 8, 4, 4, 4, 2, 2, 1, 1],
        model.sizes(),
        "the lines behind it are left alone",
    );
}

#[tokio::test]
async fn a_text_that_is_none_is_asked_for_again_and_then_given_up() {
    let script = scripted::documentary(&["I see the lamp.", "Whatever."]);
    let piece = &Draft::new(SubtitleLanguage::Spanish).missing(&script)[0];
    let endless = "sí ".repeat(1_000);
    for none in ["[suspira]", "-", " / ", endless.as_str()] {
        let answered = |good_from: usize| {
            let none = none.to_owned();
            Scripted::with_texts(move |line, turn| match line {
                "2" if turn < good_from => none.clone(),
                "2" => "Da igual.".to_owned(),
                _ => "Veo la lámpara.".to_owned(),
            })
        };
        let said = say(&answered(1), &script, SubtitleLanguage::Spanish, piece)
            .await
            .expect("the second answer has both lines");
        let mut draft = Draft::new(SubtitleLanguage::Spanish);
        draft.take(said);
        assert_eq!(vec!["Veo la lámpara.", "Da igual."], shown(&draft, &script));

        let error = say(
            &answered(usize::MAX),
            &script,
            SubtitleLanguage::Spanish,
            piece,
        )
        .await
        .expect_err("the second line never comes");
        assert!(matches!(error, TranslateError::Form { .. }), "{error:?}");
    }
}

#[tokio::test]
async fn an_address_that_fails_is_not_asked_again_here() {
    let script = counted(16);
    let model = Scripted::new(|_question, _turn| Err(ModelError::AuthFailed));
    let draft = Draft::new(SubtitleLanguage::German);
    let error = say(
        &model,
        &script,
        SubtitleLanguage::German,
        &draft.missing(&script)[0],
    )
    .await
    .expect_err("the key is refused");
    assert!(
        matches!(error, TranslateError::Model(ModelError::AuthFailed)),
        "{error:?}",
    );
    assert_eq!(1, model.asked().len());
}

#[tokio::test]
async fn a_thousand_pounds_may_lose_their_comma() {
    for (text, requests, doubts) in [
        ("Струва 1000 паунда.", 1, &[][..]),
        ("Струва 1 000 паунда.", 1, &[]),
        ("Струва 1.000 паунда.", 1, &[]),
        ("Струва хиляда паунда.", 2, &["1 Number"]),
        ("Струва 100 паунда.", 2, &["1 Number"]),
    ] {
        let script = scripted::documentary(&["It costs £1,000."]);
        let model = Scripted::with_texts(move |_line, _turn| text.to_owned());
        let (_draft, found) =
            scripted::translated(&model, &script, SubtitleLanguage::Bulgarian).await;
        assert_eq!(
            (requests, doubts),
            (model.asked().len(), &to_strs(&found)[..]),
            "{text}",
        );
    }
}

#[tokio::test]
async fn a_russian_letter_or_word_is_asked_again() {
    for (first, is_foreign) in [
        ("Виждам эта лампа.", true),
        ("Всё е тъмно тук.", true),
        ("Виждам ក лампа тук.", true),
        ("Что виждаш там?", true),
        ("Лампата е тоже тук.", true),
        ("Което виждам, нищо не е.", false),
        ("Ѝ дадох лампата, Zoë.", false),
    ] {
        let script = scripted::documentary(&["I see the lamp here."]);
        let model = Scripted::with_texts(move |_line, turn| {
            if turn == 0 {
                first
            } else {
                "Виждам лампата."
            }
            .to_owned()
        });
        let (draft, doubts) =
            scripted::translated(&model, &script, SubtitleLanguage::Bulgarian).await;
        let (requests, text) = if is_foreign {
            (2, "Виждам лампата.")
        } else {
            (1, first)
        };
        assert_eq!(
            (requests, vec![text.to_owned()]),
            (model.asked().len(), shown(&draft, &script)),
            "{first}",
        );
        assert_eq!([""; 0], doubts[..], "{first}");
    }
    let script = scripted::documentary(&["I see the lamp here."]);
    let model = Scripted::with_texts(|_line, _turn| "Что эта лампа?".to_owned());
    scripted::translated(&model, &script, SubtitleLanguage::German).await;
    assert_eq!(1, model.asked().len(), "only Bulgarian is checked for it");
}

#[tokio::test]
async fn a_wrong_form_of_address_is_asked_again_with_the_form_named() {
    for (language, form, wrong, right, how) in [
        (
            SubtitleLanguage::Bulgarian,
            "familiar",
            "Вашата лампа е тук.",
            "Твоята лампа е тук.",
            "informally: use ти (те, теб, твой, and verbs in the second person singular), never \
             Вие",
        ),
        (
            SubtitleLanguage::Bulgarian,
            "polite",
            "Искам да те видя, Том.",
            "Искам да Ви видя, Том.",
            "formally: use Вие (ви, вас, ваш, and verbs in the second person plural), never ти",
        ),
        (
            SubtitleLanguage::Bulgarian,
            "polite",
            "Виждаш лампата, нали знаеш?",
            "Виждате лампата, нали?",
            "formally: use Вие (ви, вас, ваш, and verbs in the second person plural), never ти",
        ),
        (
            SubtitleLanguage::Spanish,
            "familiar",
            "Su lámpara está aquí, usted.",
            "Tu lámpara está aquí, amigo.",
            "informally: use tú (te, ti, tu), never usted",
        ),
        (
            SubtitleLanguage::Spanish,
            "polite",
            "¿Tienes la lámpara aquí?",
            "¿Tiene la lámpara aquí?",
            "formally: use usted (le, su), never tú",
        ),
        (
            SubtitleLanguage::German,
            "familiar",
            "Haben Sie Ihre Lampe hier?",
            "Hast du deine Lampe hier?",
            "informally: use du (dich, dir, dein), never Sie",
        ),
        (
            SubtitleLanguage::German,
            "polite",
            "Hast du die Lampe hier?",
            "Haben Sie die Lampe hier?",
            "formally: use Sie (Ihnen, Ihr), never du",
        ),
    ] {
        let script = scripted::known(
            &["Is your lamp here?"],
            &[("Mara", "Tom", form)],
            &["Mara > Tom"],
        )
        .await;
        let model = Scripted::with_texts(move |_line, turn| {
            if turn == 0 { wrong } else { right }.to_owned()
        });
        let (draft, doubts) = scripted::translated(&model, &script, language).await;
        let prompts = model.prompts();
        assert_eq!(2, prompts.len(), "{wrong}");
        assert!(
            prompts[1].contains(&format!(
                "The text is film dialogue. The speaker addresses the listener {how}.\n"
            )),
            "{}",
            prompts[1],
        );
        assert_eq!(vec!["1|Is your lamp here?"], scripted::listed(&prompts[1]));
        assert_eq!(vec![right], shown(&draft, &script));
        assert_eq!([""; 0], doubts[..], "{right}");
    }
}

#[tokio::test]
async fn words_that_only_look_like_the_other_form_are_left_alone() {
    for (language, form, text) in [
        (SubtitleLanguage::Bulgarian, "polite", "Те са тук, а те не."),
        (SubtitleLanguage::Bulgarian, "polite", "Ваш ли е, Лукаш?"),
        (SubtitleLanguage::Bulgarian, "familiar", "Виенски вестник."),
        (SubtitleLanguage::Spanish, "polite", "El té está listo."),
        (SubtitleLanguage::German, "familiar", "Ich sehe sie dort."),
    ] {
        let script = scripted::known(
            &["Is it over there?"],
            &[("Mara", "Tom", form)],
            &["Mara > Tom"],
        )
        .await;
        let model = Scripted::with_texts(move |_line, _turn| text.to_owned());
        scripted::translated(&model, &script, language).await;
        assert_eq!(1, model.asked().len(), "{text}");
    }
}

#[tokio::test]
async fn a_german_sentence_may_open_with_they() {
    for (text, requests) in [
        ("Sie sind alle dort.", 1),
        ("„Sie sind alle dort.“", 1),
        ("Kommen Sie alle dort hin.", 2),
    ] {
        let script = scripted::known(
            &["They are over there."],
            &[("Mara", "Tom", "familiar")],
            &["Mara > Tom"],
        )
        .await;
        let model = Scripted::with_texts(move |_line, _turn| text.to_owned());
        scripted::translated(&model, &script, SubtitleLanguage::German).await;
        assert_eq!(requests, model.asked().len(), "{text}");
    }
}

#[tokio::test]
async fn a_slip_is_asked_again_in_halves_and_the_better_answer_stays() {
    let english: Vec<String> = (1..=12).map(uneven_line).collect();
    let english: Vec<&str> = english.iter().map(String::as_str).collect();
    let script = scripted::documentary(&english);
    // From the fourth line on each line has the text of the next one.
    let slipped = |line: &str| {
        let line: usize = line.parse().expect("a line is named by its number");
        uneven_line(if line < 4 { line } else { line + 1 })
    };
    for (second_is_right, lines_that_slip) in [(true, 0), (false, 8)] {
        let model = Scripted::with_texts(move |line, turn| {
            if turn == 0 || !second_is_right {
                slipped(line)
            } else {
                uneven_line(line.parse().expect("a line is named by its number"))
            }
        });
        let (draft, doubts) =
            scripted::translated(&model, &script, SubtitleLanguage::Spanish).await;
        assert_eq!(vec![12, 6, 6], model.sizes(), "the whole piece in halves");
        assert_eq!(
            lines_that_slip,
            doubts
                .iter()
                .filter(|doubt| doubt.ends_with("Slipped"))
                .count(),
            "{doubts:?}",
        );
        assert_eq!(second_is_right, shown(&draft, &script) == english);
    }
}

#[tokio::test]
async fn a_doubt_never_holds_a_title_back() {
    let script = scripted::documentary(&["It costs £1,000, all of the lamp on the pier."]);
    let model = Scripted::with_texts(|_line, _turn| "Это.".to_owned());
    let (draft, doubts) = scripted::translated(&model, &script, SubtitleLanguage::Bulgarian).await;
    assert_eq!(vec!["Это."], shown(&draft, &script));
    assert_eq!(vec!["1 Number"], doubts);
}

#[tokio::test]
async fn a_second_request_that_never_has_the_asked_form_keeps_the_first_answer() {
    const LONG: &str = "Voy a mirar la lámpara vieja que está allí, sobre el muelle del puerto, desde \
                        hace tantos años.";
    for (english, first, doubt) in [
        ("Is it 1,000?", "¿Son muchas?", "1 Number"),
        ("Is it very far away?", "No.", "1 TooShort"),
        ("Look at your lamp.", "Mira tu lámpara.", "1 Address"),
        ("I look at the old lamp over there.", LONG, "1 TooLong"),
    ] {
        let script =
            scripted::known(&[english], &[("Mara", "Tom", "polite")], &["Mara > Tom"]).await;
        let model = Scripted::new(first_then_no_form(move |_line| first.to_owned()));
        let (draft, doubts) =
            scripted::translated(&model, &script, SubtitleLanguage::Spanish).await;
        assert_eq!(3, model.asked().len(), "{doubt}: it is asked twice more");
        assert_eq!(vec![doubt], doubts);
        assert_eq!(first, shown(&draft, &script)[0]);
    }

    let english: Vec<String> = (1..=12).map(uneven_line).collect();
    let english: Vec<&str> = english.iter().map(String::as_str).collect();
    let script = scripted::documentary(&english);
    let model = Scripted::new(first_then_no_form(|line| {
        uneven_line(line.parse::<usize>().expect("a line has a number") + 1)
    }));
    let (draft, doubts) = scripted::translated(&model, &script, SubtitleLanguage::Spanish).await;
    assert_eq!(uneven_line(2), shown(&draft, &script)[0]);
    assert!(doubts.contains(&"1 Slipped".to_owned()), "{doubts:?}");
}

#[tokio::test]
async fn a_line_too_long_for_its_time_is_said_shorter() {
    let english = format!("{}.", "a".repeat(70));
    for (first, second, requests, shown_text, doubts) in [
        (70, 60, 1, 70, &[][..]),
        (71, 60, 2, 60, &[]),
        (71, 36, 2, 36, &[]),
        (71, 35, 2, 71, &["1 TooLong"]),
        (71, 71, 2, 71, &["1 TooLong"]),
        (80, 75, 2, 75, &["1 TooLong"]),
    ] {
        // Its row and the pause behind it leave room for 64 characters.
        let script = scripted::documentary(&[&english, "Good."]);
        let model = Scripted::with_texts(move |line, turn| match (line, turn) {
            ("1", 0) => "b".repeat(first),
            ("1", _) => "c".repeat(second),
            _ => "Bien.".to_owned(),
        });
        let (draft, found) = scripted::translated(&model, &script, SubtitleLanguage::Spanish).await;
        assert_eq!(
            (requests, shown_text, doubts),
            (
                model.asked().len(),
                shown(&draft, &script)[0].len(),
                &to_strs(&found)[..],
            ),
            "{first} characters, then {second}",
        );
        if 1 < requests {
            assert_eq!(
                vec![format!("1 | 64 | {english} | {}", "b".repeat(first))],
                scripted::listed(&model.prompts()[1]),
            );
        }
    }
}

#[tokio::test]
async fn the_number_of_characters_behind_a_shorter_text_is_no_text() {
    let plain = format!("{}.", "a".repeat(70));
    // The first text has one of its two numbers, so it lacks none for the check.
    let numbered = format!("60 {} 1,000.", "a".repeat(60));
    let long = "b".repeat(80);
    let long_with_60 = format!("60 {}", "b".repeat(77));
    let short = "c".repeat(50);
    for (english, first, count, stays) in [
        (&plain, &long, " (48)", false),
        (&plain, &long, " 60", false),
        (&plain, &long, " 7", true),
        (&plain, &long_with_60, " 60", true),
        (&numbered, &long_with_60, " 1000", true),
        (&numbered, &long_with_60, " 1 000", true),
        (&numbered, &long_with_60, " (52)", false),
    ] {
        let script = scripted::documentary(&[english, "Good."]);
        let (first, second) = (first.clone(), format!("{short}{count}"));
        let expected = if stays { &second } else { &short }.clone();
        let model = Scripted::with_texts(move |line, turn| match (line, turn) {
            ("1", 0) => first.clone(),
            ("1", _) => second.clone(),
            _ => "Bien.".to_owned(),
        });
        let (draft, _doubts) =
            scripted::translated(&model, &script, SubtitleLanguage::Spanish).await;
        assert_eq!(expected, shown(&draft, &script)[0], "{count} of {english}");
    }
}

#[tokio::test]
async fn a_shorter_text_is_measured_without_the_number_behind_it() {
    let english = format!("{}.", "a".repeat(70));
    let script = scripted::documentary(&[&english, "Good."]);
    for (characters, is_taken) in [(35, false), (36, true)] {
        let model = Scripted::with_texts(move |line, turn| match (line, turn) {
            ("1", 0) => "b".repeat(71),
            ("1", _) => format!("{} (48)", "c".repeat(characters)),
            _ => "Bien.".to_owned(),
        });
        let (draft, _doubts) =
            scripted::translated(&model, &script, SubtitleLanguage::Spanish).await;
        let expected = if is_taken {
            "c".repeat(characters)
        } else {
            "b".repeat(71)
        };
        assert_eq!(expected, shown(&draft, &script)[0], "{characters}");
    }
}

#[tokio::test]
async fn a_line_that_gets_no_shorter_text_keeps_none_of_the_others_from_theirs() {
    let english = format!("{}.", "a".repeat(70));
    let script = scripted::documentary(&[&english, &english, &english, "Good."]);
    let model = Scripted::with_texts(|line, turn| match (line, turn) {
        (_line, 0) => "b".repeat(71),
        ("2", _turn) => String::new(),
        _ => "c".repeat(60),
    });
    let (draft, doubts) = scripted::translated(&model, &script, SubtitleLanguage::Spanish).await;
    assert_eq!(vec![4, 3, 3, 1, 2, 2, 1, 1, 1], model.sizes());
    let lengths: Vec<usize> = shown(&draft, &script).iter().map(String::len).collect();
    assert_eq!(vec![60, 71, 60, 71], lengths);
    assert_eq!(vec!["2 TooLong"], doubts);
}

#[tokio::test]
async fn speakers_of_one_row_share_its_room() {
    let script = scripted::documentary(&["- One two three.\n- Four.", "Good."]);
    let model = Scripted::with_texts(|line, turn| match (line, turn) {
        ("1b", 0) => "b".repeat(20),
        ("1b", _) => "c".repeat(15),
        ("1a", _) => "a".repeat(40),
        _ => "Bien.".to_owned(),
    });
    scripted::translated(&model, &script, SubtitleLanguage::Spanish).await;
    assert_eq!(
        vec!["1b | 16 | Four. | bbbbbbbbbbbbbbbbbbbb"],
        scripted::listed(&model.prompts()[1]),
        "a quarter of 64 characters for a quarter of the English",
    );
}

#[tokio::test]
async fn a_cut_falls_at_the_comma() {
    for (language, text, parts) in [
        (
            SubtitleLanguage::Bulgarian,
            "Когато лампата угасна, всички ние най-сетне заспахме",
            ["Когато лампата угасна,", "всички ние най-сетне заспахме"],
        ),
        (
            SubtitleLanguage::Bulgarian,
            "Стояхме дълго време там защото лампата беше угаснала",
            ["Стояхме дълго време там", "защото лампата беше угаснала"],
        ),
        (
            SubtitleLanguage::German,
            "Wir standen lange dort drüben \"weil\" keine Lampe mehr brannte",
            [
                "Wir standen lange dort drüben",
                "\"weil\" keine Lampe mehr brannte",
            ],
        ),
        (SubtitleLanguage::Spanish, "Estuvimos", ["Estuvimos", ""]),
    ] {
        let script = scripted::documentary(&["We stood there for so long", "since it was so dark"]);
        let model = Scripted::with_texts(move |_line, _turn| text.to_owned());
        let (draft, _doubts) = scripted::translated(&model, &script, language).await;
        let parts: Vec<&str> = parts.into_iter().filter(|part| !part.is_empty()).collect();
        assert_eq!(parts, shown(&draft, &script));
    }
}

#[tokio::test]
async fn a_stopped_draft_goes_on_at_its_next_piece() {
    let script = counted(85);
    let model = Scripted::with_texts(|line, _turn| german(line));
    let mut draft = Draft::new(SubtitleLanguage::German);
    let pieces = draft.missing(&script);
    assert_eq!(
        (3, 0, None),
        (pieces.len(), draft.done(&script), draft.subtitle(&script))
    );

    let said = say(&model, &script, SubtitleLanguage::German, &pieces[1])
        .await
        .expect("the model answers");
    draft.take(said);
    assert_eq!((40, None), (draft.done(&script), draft.subtitle(&script)));

    let stored = serde_json::to_string(&draft).expect("a draft serializes");
    let mut draft: Draft = serde_json::from_str(&stored).expect("a draft deserializes");
    assert_eq!(
        vec![pieces[0].clone(), pieces[2].clone()],
        draft.missing(&script)
    );
    for piece in draft.missing(&script) {
        let said = say(&model, &script, SubtitleLanguage::German, &piece)
            .await
            .expect("the model answers");
        draft.take(said);
    }
    assert_eq!((85, vec![]), (draft.done(&script), draft.missing(&script)));
    assert_eq!(85, shown(&draft, &script).len());
}

// `count` rows, each a sentence of its own.
fn counted(count: usize) -> Script {
    let texts: Vec<String> = (1..=count)
        .map(|row| format!("This is row {row}."))
        .collect();
    let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
    scripted::documentary(&texts)
}

fn german(line: &str) -> String {
    format!("Das ist Zeile {line}.")
}

// No line is like the one beside it, so a text that slipped fits its neighbour better.
fn uneven_line(line: usize) -> String {
    let end = if line.is_multiple_of(2) { "?" } else { "." };
    format!("{}{end}", "abcdef ghi ".repeat(2 + line % 3).trim())
}

fn first_then_no_form<T>(
    text: T,
) -> impl Fn(&Question, usize) -> Result<String, ModelError> + Send + Sync
where
    T: Fn(&str) -> String + Send + Sync,
{
    move |question, turn| {
        Ok(if turn == 0 {
            scripted::texts(question, &text)
        } else {
            NO_FORM.to_owned()
        })
    }
}

// What stands in the rows of the finished file, each text in one line.
fn shown(draft: &Draft, script: &Script) -> Vec<String> {
    draft
        .subtitle(script)
        .expect("the draft is finished")
        .split("\n\n")
        .filter_map(|subtitle| subtitle.splitn(3, '\n').nth(2))
        .map(|text| text.trim_end().replace('\n', " "))
        .collect()
}

fn to_strs(texts: &[String]) -> Vec<&str> {
    texts.iter().map(String::as_str).collect()
}
