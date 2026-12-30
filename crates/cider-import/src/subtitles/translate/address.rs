//! Who speaks to whom in a line, and the form of address between them.

use std::fmt::{self, Display};

use cider_core::{Sex, SubtitleLanguage};
use serde::{Deserialize, Serialize};

use super::cast;

/// How one person addresses another.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Form {
    Familiar,
    Polite,
}

impl Form {
    pub const ALL: [Self; 2] = [Self::Familiar, Self::Polite];

    // English knows one form.
    const fn pronoun(self, language: SubtitleLanguage) -> &'static str {
        match (language, self) {
            (SubtitleLanguage::English, _) => "you",
            (SubtitleLanguage::Spanish, Self::Familiar) => "tú",
            (SubtitleLanguage::Spanish, Self::Polite) => "usted",
            (SubtitleLanguage::German, Self::Familiar) => "du",
            (SubtitleLanguage::German, Self::Polite) => "Sie",
            (SubtitleLanguage::Bulgarian, Self::Familiar) => "ти",
            (SubtitleLanguage::Bulgarian, Self::Polite) => "Вие",
        }
    }

    /// How a request asks for this form in `language`.
    pub const fn described(self, language: SubtitleLanguage) -> &'static str {
        match (language, self) {
            (SubtitleLanguage::English, _) => "with you",
            (SubtitleLanguage::Spanish, Self::Familiar) => {
                "informally: use tú (te, ti, tu), never usted"
            }
            (SubtitleLanguage::Spanish, Self::Polite) => "formally: use usted (le, su), never tú",
            (SubtitleLanguage::German, Self::Familiar) => {
                "informally: use du (dich, dir, dein), never Sie"
            }
            (SubtitleLanguage::German, Self::Polite) => "formally: use Sie (Ihnen, Ihr), never du",
            (SubtitleLanguage::Bulgarian, Self::Familiar) => {
                "informally: use ти (те, теб, твой, and verbs in the second person singular), never Вие"
            }
            (SubtitleLanguage::Bulgarian, Self::Polite) => {
                "formally: use Вие (ви, вас, ваш, and verbs in the second person plural), never ти"
            }
        }
    }

    const fn manner(self) -> &'static str {
        match self {
            Self::Familiar => "informal",
            Self::Polite => "formal",
        }
    }
}

/// As an answer names it.
impl Display for Form {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.serialize(f)
    }
}

/// Who is spoken to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Listener {
    One(Sex),
    Several,
}

/// What is known of a line's people, at least one thing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Address {
    speaker: Option<Sex>,
    listener: Option<Listener>,
    form: Option<Form>,
}

impl Address {
    pub fn try_new(
        speaker: Option<Sex>,
        listener: Option<Listener>,
        form: Option<Form>,
    ) -> Option<Self> {
        (speaker.is_some() || listener.is_some() || form.is_some()).then_some(Self {
            speaker,
            listener,
            form,
        })
    }

    pub const fn form(self) -> Option<Form> {
        self.form
    }

    /// The note in a request for `language`: `a woman speaks to a man,
    /// informal, with ти`.
    pub fn note(self, language: SubtitleLanguage) -> String {
        let speaker = self
            .speaker
            .map(|sex| format!("a {} speaks", cast::sex_word(sex)));
        let listener = self.listener.map(|listener| match listener {
            Listener::One(sex) => format!("to a {}", cast::sex_word(sex)),
            Listener::Several => "to several people".to_owned(),
        });
        let people = joined([speaker, listener], " ");
        let form = self
            .form
            .map(|form| format!("{}, with {}", form.manner(), form.pronoun(language)));
        joined([people, form], ", ").unwrap_or_default()
    }
}

fn joined(parts: [Option<String>; 2], between: &str) -> Option<String> {
    let parts: Vec<String> = parts.into_iter().flatten().collect();
    (!parts.is_empty()).then(|| parts.join(between))
}
