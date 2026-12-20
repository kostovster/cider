//! Grouping stage: decode each `slsk://` row into `(peer, folder, filename)`
//! and bucket the per-file rows by `(peer, album folder)`, a disc folder's rows
//! under its parent album folder.
//!
//! A [`std::collections::BTreeMap`] keyed by `(peer, folder)` makes the
//! grouping order deterministic and independent of the input row order — the
//! foundation the pipeline's permutation-invariance rests on.

use std::collections::BTreeMap;

use cider_common::slsk::{SEPARATORS, SlskAddress};
use cider_core::{AudioAttributes, SourceSignals};
use cider_download::AlbumFolder;
use cider_indexers::Release;
use url::Url;

/// One decoded per-file row within a folder: its bare filename plus the
/// per-file signals the candidate needs (size, audio attributes, peer signals).
pub(super) struct FolderFile {
    pub folder: String,
    /// The bare filename component (the last path segment), raw.
    pub filename: String,
    /// The file's size in bytes.
    pub size_bytes: u64,
    /// Per-file audio attributes, when the source reported them.
    pub audio: Option<AudioAttributes>,
    /// The responding peer's ranking signals, when reported.
    pub signals: Option<SourceSignals>,
}

/// Group `releases` by `(peer, album folder)`. A row whose `slsk://` URL does
/// not decode to a non-empty peer and filename is skipped.
pub(super) fn group(releases: &[Release]) -> BTreeMap<(String, String), Vec<FolderFile>> {
    let mut folders: BTreeMap<(String, String), Vec<FolderFile>> = BTreeMap::new();
    for release in releases {
        let Some((peer, folder, filename)) = decode(&release.download_url) else {
            continue;
        };
        let album = AlbumFolder::of(&folder).album().to_owned();
        folders.entry((peer, album)).or_default().push(FolderFile {
            folder,
            filename,
            size_bytes: release.size_bytes,
            audio: release.audio,
            signals: release.source_signals,
        });
    }
    folders
}

// Splits the decoded path at its LAST separator, handling both `\` (the common Soulseek/Windows case) and `/`.
pub(super) fn decode(url: &Url) -> Option<(String, String, String)> {
    let SlskAddress { peer, path } = SlskAddress::parse(url.as_str())?;
    let (folder, filename) = path.rfind(SEPARATORS).map_or_else(
        || (String::new(), path.clone()),
        |idx| (path[..idx].to_owned(), path[idx + 1..].to_owned()),
    );
    if peer.is_empty() || filename.is_empty() {
        return None;
    }
    Some((peer, folder, filename))
}
