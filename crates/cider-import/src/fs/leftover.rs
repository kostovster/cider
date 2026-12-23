//! A file left beside media that moved: it takes its free name in the new
//! folder, or goes when that name holds the same bytes.

use std::io;
use std::path::PathBuf;

use super::staging::{self, CopyCheck};
use super::{FileOpError, compare, delete, temp_name};

#[derive(Debug, PartialEq, Eq)]
pub enum Leftover {
    // Home holds a byte-identical file of the same name.
    Delete(PathBuf),
    MoveInto { from: PathBuf, to: PathBuf },
}

pub fn leftover_blocking(from: PathBuf, to: PathBuf) -> Option<Leftover> {
    match std::fs::symlink_metadata(&to) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Some(Leftover::MoveInto { from, to }),
        Ok(meta) if meta.is_file() => compare::same_bytes_blocking(&from, &to)
            .inspect_err(|err| {
                tracing::info!(path = %from.display(), error = %err, "a leftover cannot be compared with its title folder's copy");
            })
            .ok()
            .filter(|same| *same)
            .map(|_same| Leftover::Delete(from)),
        Ok(_other) => None,
        Err(err) => {
            tracing::info!(path = %to.display(), error = %err, "a leftover's name in its title folder cannot be read");
            None
        }
    }
}

pub fn settle_leftover_blocking(leftover: &Leftover) -> Result<(), FileOpError> {
    match leftover {
        Leftover::Delete(path) => {
            tracing::info!(path = %path.display(), "deleting a leftover its title folder holds a copy of");
            delete::delete_blocking(path)
        }
        Leftover::MoveInto { from, to } => {
            tracing::info!(from = %from.display(), to = %to.display(), "moving a leftover into its title folder");
            let tmp = temp_name::temp_path_for(to);
            staging::hardlink_or_copy_blocking(from, &tmp, CopyCheck::SourceUnchanged)
                .and_then(|()| {
                    staging::commit_blocking(&tmp, to)
                        .inspect_err(|_err| staging::remove_staged_blocking(&tmp))
                })
                .and_then(|()| delete::delete_blocking(from))
        }
    }
}
