//! Whether imports from each download client into each root folder hard-link,
//! as last checked.

/// Whether imports from one download client into one root folder hard-link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HardlinkVerdict {
    /// A real hard link from the client's downloads folder succeeded.
    Linked,
    /// The link was refused across devices: imports into the root copy.
    Copies,
    /// The pair could not be tested, and why.
    Untested {
        /// What kept the pair from being tested.
        reason: String,
    },
}

/// One (download client, root folder) hard-link check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HardlinkCheck {
    /// The download client's name.
    pub client: String,
    /// The root folder's row id.
    pub root_folder_id: i64,
    /// The root folder's path.
    pub root: String,
    /// The client's downloads folder as cider reads it, or `None` when the
    /// client could not say.
    pub downloads: Option<String>,
    /// Whether imports from the client into the root hard-link.
    pub verdict: HardlinkVerdict,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HardlinkRound {
    pub checked_at: Option<i64>,
    pub checks: Vec<HardlinkCheck>,
}
