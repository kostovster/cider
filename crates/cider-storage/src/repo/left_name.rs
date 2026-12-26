//! The old names of albums' files that are still to go from the disk.

use std::path::PathBuf;

/// What an old name is beside the name that stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeftBy {
    /// Its file moved: the two are names of one file.
    Move,
    /// Its file was a copy: the two are files holding the same bytes.
    Copy,
}

/// A name a file of an album left, still to go from the disk, and the name its
/// content stands under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeftName {
    pub name: PathBuf,
    pub stands: PathBuf,
    pub by: LeftBy,
}
