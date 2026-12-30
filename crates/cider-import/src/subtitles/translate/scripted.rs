use std::sync::{Mutex, PoisonError};

use async_trait::async_trait;
use cider_models::{ModelError, Question, Translator};
use serde_json::{Map, Value};

type Answers = dyn Fn(&Question, usize) -> Result<String, ModelError> + Send + Sync;

// A model that answers by the question and by how many it was asked before.
pub struct Scripted {
    answers: Box<Answers>,
    asked: Mutex<Vec<Question>>,
}

impl Scripted {
    pub fn new<A>(answers: A) -> Self
    where
        A: Fn(&Question, usize) -> Result<String, ModelError> + Send + Sync + 'static,
    {
        Self {
            answers: Box::new(answers),
            asked: Mutex::new(Vec::new()),
        }
    }

    // One that has a text for each key it is asked for.
    pub fn with_texts<T>(text: T) -> Self
    where
        T: Fn(&str, usize) -> String + Send + Sync + 'static,
    {
        Self::new(move |question, turn| Ok(texts(question, |key| text(key, turn))))
    }

    pub fn asked(&self) -> Vec<Question> {
        self.asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    // How many texts each question asked for, in their order.
    pub fn sizes(&self) -> Vec<usize> {
        self.asked()
            .iter()
            .map(|question| keys(question).len())
            .collect()
    }
}

#[async_trait]
impl Translator for Scripted {
    async fn answer(&self, question: &Question) -> Result<String, ModelError> {
        let turn = {
            let mut asked = self.asked.lock().unwrap_or_else(PoisonError::into_inner);
            asked.push(question.clone());
            asked.len() - 1
        };
        (self.answers)(question, turn)
    }
}

// An answer with a text for each key of `question`.
pub fn texts<T>(question: &Question, text: T) -> String
where
    T: Fn(&str) -> String,
{
    let texts: Map<String, Value> = keys(question)
        .into_iter()
        .map(|key| {
            let text = text(&key);
            (key, text.into())
        })
        .collect();
    Value::from(texts).to_string()
}

pub fn keys(question: &Question) -> Vec<String> {
    question.schema["properties"]
        .as_object()
        .expect("a schema names its fields")
        .keys()
        .cloned()
        .collect()
}
