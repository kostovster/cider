//! Whether an imported file is a hard link of the download it came from.

use std::os::unix::fs::MetadataExt as _;
use std::path::Path;

/// Whether `landed` exists and is a hard link of `downloaded` (same device and
/// inode).
pub fn is_hard_link_of(downloaded: &Path, landed: &Path) -> bool {
    let inode = |path: &Path| {
        std::fs::metadata(path)
            .ok()
            .map(|meta| (meta.dev(), meta.ino()))
    };
    inode(landed).is_some_and(|landed| Some(landed) == inode(downloaded))
}
