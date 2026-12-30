//! The characters a request can name.

use cider_core::CastMember;
use serde::{Deserialize, Serialize};

// The film in the trial with the most characters has 33; more only make a request longer.
const MOST_NAMES: usize = 40;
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
            let name = bare_name(&name);
            if is_character(name) && cast.iter().all(|member| member.name != name) {
                cast.push(CastMember {
                    name: name.to_owned(),
                    sex,
                });
            }
        }
        cast.truncate(MOST_NAMES);
        Self(cast)
    }
}

impl From<Vec<CastMember>> for Cast {
    fn from(members: Vec<CastMember>) -> Self {
        Self::new(members)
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
