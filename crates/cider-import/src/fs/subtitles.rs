//! The subtitles named after a video, which follow it to its new name.

use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

use super::roots::ReachableRoots;
use super::{self as fs, FileOpError, leftover, own_subtitles};
use crate::subtitles::SubtitleName;

const SUBTITLE_EXTENSIONS: [&str; 8] = ["srt", "ass", "ssa", "sub", "idx", "vtt", "sup", "smi"];

/// Settle the subtitles named after the video `from` against the video `to`.
///
/// `<from stem>.<rest>` moves beside `to` as `<to stem>.<rest>` when that name
/// is free, is deleted when the file of that name holds its bytes, and stays
/// otherwise; `true` when none stays. One cider made is named after `from` only
/// while its stem is exactly `from`'s and no video of that stem stands.
///
/// # Errors
/// `OutsideLibrary` for a subtitle or destination outside the roots; the first
/// move or delete that fails. The subtitles settled before it stay settled.
pub async fn move_subtitles(
    roots: Vec<PathBuf>,
    from: PathBuf,
    to: PathBuf,
) -> Result<bool, FileOpError> {
    fs::blocking(&from.clone(), move || {
        move_subtitles_blocking(roots, &from, &to)
    })
    .await
}

fn move_subtitles_blocking(
    roots: Vec<PathBuf>,
    from: &Path,
    to: &Path,
) -> Result<bool, FileOpError> {
    let (Some(folder), Some(stem), Some(home), Some(new_stem)) = (
        from.parent(),
        from.file_stem().and_then(OsStr::to_str),
        to.parent(),
        to.file_stem().and_then(OsStr::to_str),
    ) else {
        return Ok(true);
    };
    if folder == home && stem == new_stem {
        return Ok(true);
    }
    let roots = ReachableRoots::resolve_blocking(roots);
    match std::fs::read_dir(folder) {
        Ok(entries) => {
            let is_bereft = !own_subtitles::video_stands_blocking(from)?;
            let mut settled = true;
            for entry in entries {
                let entry = entry.map_err(|err| FileOpError::from_io(folder, err))?;
                let name = entry.file_name();
                let Some(rest) = name
                    .to_str()
                    .filter(|name| {
                        SubtitleName::parse(name).is_none_or(|own| is_bereft && own.stem() == stem)
                    })
                    .and_then(|name| subtitle_suffix(name, stem))
                else {
                    continue;
                };
                let path = entry.path();
                if !entry
                    .file_type()
                    .map_err(|err| FileOpError::from_io(&path, err))?
                    .is_file()
                {
                    continue;
                }
                let dest = home.join(format!("{new_stem}{rest}"));
                roots.destination_blocking(&dest)?;
                let Some(source) = roots.target_blocking(&path)? else {
                    continue;
                };
                if let Some(leftover) = leftover::leftover_blocking(source, dest) {
                    leftover::settle_leftover_blocking(&leftover)?;
                } else {
                    tracing::info!(subtitle = %path.display(), "a subtitle stays: another file holds its name beside the kept video");
                    settled = false;
                }
            }
            Ok(settled)
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(err) => Err(FileOpError::from_io(folder, err)),
    }
}

/// What stands behind `stem` in the name `name` of a subtitle of the video of
/// that stem, from its first dot on; [`None`] for any other name.
pub fn subtitle_suffix<'name>(name: &'name str, stem: &str) -> Option<&'name str> {
    let rest = name
        .strip_prefix(stem)
        .filter(|rest| rest.starts_with('.'))?;
    let (_before, extension) = rest.rsplit_once('.')?;
    SUBTITLE_EXTENSIONS
        .iter()
        .any(|subtitle| subtitle.eq_ignore_ascii_case(extension))
        .then_some(rest)
}

#[cfg(test)]
mod test;
