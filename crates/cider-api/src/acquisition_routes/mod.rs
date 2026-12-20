//! The acquisition-status read: why a movie, episode or album is or is not
//! downloading, computed from existing rows when it is read (no stored state).

pub mod album;
pub mod episode;
#[cfg(test)]
mod fixtures;
pub mod movie;
pub(crate) mod shared;
pub mod view;
