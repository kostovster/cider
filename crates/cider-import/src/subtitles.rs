//! Subtitles cider makes: the English of a video, and its translations.

mod look;
mod media;
mod name;
mod rows;
mod shown;
mod sound;
mod source;
mod srt;
mod stuck;
mod tracks;
// Public as a module: its items read under its name (`translate::read`,
// `translate::say`, `translate::sample`).
pub mod translate;

pub use look::{beside, look_into, stamp};
pub use media::{MediaError, MediaTools};
pub use name::SubtitleName;
pub use rows::{At, Cue, NoRows, Origin, Rows};
pub use sound::{Piece, Sound};
pub use source::{English, NoEnglish, TextSource, english, heard};
pub use stuck::Judged;
