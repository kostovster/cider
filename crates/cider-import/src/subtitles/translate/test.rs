use std::collections::{BTreeMap, BTreeSet};

use cider_core::SubtitleLanguage;
use serde_json::json;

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
    let asked: Vec<_> = model
        .asked()
        .into_iter()
        .map(|question| (question.prompt, question.schema, question.answer_tokens))
        .collect();
    assert_eq!(
        vec![(
            "You are a professional translator from English. Translate the English sentence below \
             into each of these languages: Spanish (es), Bulgarian (bg). Produce only the \
             translations, each under the code of its language, without any additional \
             explanations or commentary.\n\n\nDid you miss me?"
                .to_owned(),
            json!({
                "type": "object",
                "required": ["es", "bg"],
                "properties": {"es": {"type": "string"}, "bg": {"type": "string"}},
                "additionalProperties": false,
            }),
            200,
        )],
        asked,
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
async fn a_sample_that_never_has_its_form_names_the_languages() {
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
        matches!(&error, TranslateError::Form { first, last } if first == "es" && last == "bg"),
        "the request failed as a whole: {error:?}",
    );
    assert_eq!(vec![3, 3], model.sizes(), "it is asked for twice");
}
