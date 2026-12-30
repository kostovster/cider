//! Who speaks to whom in a line, and the form of address between them.

use serde::{Deserialize, Serialize};

/// How one person addresses another.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Form {
    Familiar,
    Polite,
}

impl Form {
    pub const ALL: [Self; 2] = [Self::Familiar, Self::Polite];
}
