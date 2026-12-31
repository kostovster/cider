use std::collections::{BTreeMap, BTreeSet};

use cider_core::SubtitleLanguage;
use cider_models::{AnswerForm, Question};

use super::scripted::Scripted;
use super::{TranslateError, sample};

#[tokio::test]
async fn a_sample_asks_for_all_languages_in_one_request() {
    let model = Scripted::with_texts(|language, _turn| format!(" {language}:\n Harbor "));
    assert_eq!(
        BTreeMap::from([
            (SubtitleLanguage::English, "Did you miss me?".to_owned()),
            (SubtitleLanguage::Spanish, "es: Harbor".to_owned()),
            (SubtitleLanguage::Bulgarian, "bg: Harbor".to_owned()),
        ]),
        sample(
            &model,
            &BTreeSet::from([
                SubtitleLanguage::Bulgarian,
                SubtitleLanguage::English,
                SubtitleLanguage::Spanish,
            ]),
        )
        .await
        .expect("the model answers"),
    );
    let text = AnswerForm::Text { most_chars: None };
    assert_eq!(
        vec![Question {
            prompt: "You are a professional translator from English. Translate the English \
                     sentence below into each of these languages: Spanish (es), Bulgarian (bg). \
                     Produce only the translations, each under the code of its language, without \
                     any additional explanations or commentary.\n\n\nDid you miss me?"
                .to_owned(),
            form: AnswerForm::Fields(vec![
                ("es".to_owned(), text.clone()),
                ("bg".to_owned(), text),
            ]),
            answer_tokens: 200,
        }],
        model.asked(),
    );
}

#[tokio::test]
async fn a_sample_of_english_alone_asks_nothing() {
    let model = Scripted::with_texts(|_language, _turn| String::new());
    for (languages, sentences) in [
        (BTreeSet::new(), BTreeMap::new()),
        (
            BTreeSet::from([SubtitleLanguage::English]),
            BTreeMap::from([(SubtitleLanguage::English, "Did you miss me?".to_owned())]),
        ),
    ] {
        assert_eq!(
            sentences,
            sample(&model, &languages).await.expect("nothing can fail"),
        );
    }
    assert!(model.asked().is_empty(), "the model is left alone");
}

#[tokio::test]
async fn a_sample_that_never_has_its_form_names_the_language_that_never_came() {
    let model = Scripted::with_texts(|language, _turn| {
        if language == "es" { "Hola" } else { "" }.to_owned()
    });
    let error = sample(
        &model,
        &BTreeSet::from([
            SubtitleLanguage::Spanish,
            SubtitleLanguage::German,
            SubtitleLanguage::Bulgarian,
        ]),
    )
    .await
    .expect_err("two languages never come");
    assert!(
        matches!(&error, TranslateError::Form { line } if line == "de"),
        "{error:?}",
    );
    assert_eq!(vec![3, 3, 1, 2, 2, 1, 1], model.sizes());
    let named: Vec<String> = model
        .prompts()
        .iter()
        .filter_map(|prompt| {
            let (_before, named) = prompt.split_once("each of these languages: ")?;
            named
                .split_once(". ")
                .map(|(named, _after)| named.to_owned())
        })
        .collect();
    let all = "Spanish (es), German (de), Bulgarian (bg)";
    let two = "German (de), Bulgarian (bg)";
    assert_eq!(
        vec![
            all,
            all,
            "Spanish (es)",
            two,
            two,
            "German (de)",
            "German (de)"
        ],
        named,
        "a request names the languages it asks for",
    );
}
