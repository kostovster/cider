/// Whether a character is a man or a woman.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum Sex {
    Man,
    Woman,
}

/// A character of a title as the film database names it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CastMember {
    pub name: String,
    /// [`None`] when the film database does not say.
    pub sex: Option<Sex>,
}
