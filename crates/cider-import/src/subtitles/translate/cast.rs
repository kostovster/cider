//! The characters a request can name.

use cider_core::{CastMember, Sex};
use serde::{Deserialize, Serialize};

#[cfg(test)]
mod test;

// The film in the trial with the most characters has 33; more only make a request longer.
const MOST_NAMES: usize = 40;
const DIALOGUE_NAMES: usize = 2;
const REMARK: char = '(';
const OTHER_NAME: &str = " / ";
// What parts the names in the answers.
const NAME_SEPARATORS: [char; 2] = ['>', '|'];
const NO_CHARACTERS: [&str; 5] = ["Self", "Himself", "Herself", "Themselves", "Narrator"];
const AS_ONESELF: &str = "Self -";

/// The characters a request can name: distinct names in billing order, 40 at
/// most.
///
/// # Wire format
/// `[{"name", "sex"}, …]`; names a request cannot use are left out on reading
/// too.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "Vec<CastMember>")]
pub struct Cast(Vec<CastMember>);

impl Cast {
    /// The members a request can name. A name loses what stands after its
    /// first `(` or ` / `; a narrator and an actor as himself are left out.
    #[must_use]
    pub fn new(members: Vec<CastMember>) -> Self {
        let mut cast: Vec<CastMember> = Vec::new();
        for CastMember { name, sex } in members {
            if cast.len() == MOST_NAMES {
                break;
            }
            let name = bare_name(&name);
            if is_character(name) && cast.iter().all(|member| member.name != name) {
                cast.push(CastMember {
                    name: name.to_owned(),
                    sex,
                });
            }
        }
        Self(cast)
    }

    pub(super) fn is_dialogue(&self) -> bool {
        DIALOGUE_NAMES <= self.0.len()
    }

    pub(super) fn names(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(|member| member.name.as_str())
    }

    pub(super) fn sex_of(&self, name: &str) -> Option<Sex> {
        self.0
            .iter()
            .find(|member| member.name == name)
            .and_then(|member| member.sex)
    }

    // The line of a request that names everybody.
    pub(super) fn introduced(&self) -> String {
        let characters: Vec<String> = self
            .0
            .iter()
            .map(|member| format!("{} ({})", member.name, member.sex.map_or("?", sex_word)))
            .collect();
        format!("The characters: {}.\n", characters.join(", "))
    }
}

impl From<Vec<CastMember>> for Cast {
    fn from(members: Vec<CastMember>) -> Self {
        Self::new(members)
    }
}

pub const fn sex_word(sex: Sex) -> &'static str {
    match sex {
        Sex::Man => "man",
        Sex::Woman => "woman",
    }
}

fn bare_name(name: &str) -> &str {
    let name = name.split_once(REMARK).map_or(name, |(name, _rest)| name);
    name.split_once(OTHER_NAME)
        .map_or(name, |(name, _rest)| name)
        .trim()
}

fn is_character(name: &str) -> bool {
    !name.is_empty()
        && !name.contains(NAME_SEPARATORS)
        && !NO_CHARACTERS.contains(&name)
        && !name.starts_with(AS_ONESELF)
}
