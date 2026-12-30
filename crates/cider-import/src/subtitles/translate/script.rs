//! A video's English with what is known of its people.

use serde::{Deserialize, Serialize};

use crate::subtitles::rows::Rows;
use crate::subtitles::shown::{self, Shown};

use super::cast::Cast;

#[cfg(test)]
mod test;

/// A video's English with what is known of its people.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Script {
    rows: Rows,
    cast: Cast,
}

impl Script {
    #[must_use]
    pub const fn new(rows: Rows, cast: Cast) -> Self {
        Self { rows, cast }
    }

    /// The rows in which something is said.
    #[must_use]
    pub fn lines(&self) -> usize {
        self.rows.spoken().count()
    }

    /// The `.srt` of the English itself.
    #[must_use]
    pub fn english(&self) -> String {
        let shown: Vec<Shown> = self
            .rows
            .spoken()
            .filter_map(|row| Shown::of(row, row.row().said()))
            .collect();
        shown::write(&shown)
    }
}
