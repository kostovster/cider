//! Pack-aware album selection from a `.torrent`'s file tree.
//!
//! A discography / multi-album pack torrent carries several album folders under
//! one root. Before one
//! is grabbed, this module answers the question the grab needs: *does this pack
//! contain the wanted album, and if so which of its files are that album's?*

use std::collections::{BTreeMap, BTreeSet};

use cider_core::SlotTitle;
use cider_download::WantedFiles;

use super::ExpectedAlbum;
use super::tier::file_tier;
use crate::torrent_meta::{FileListing, TorrentFileEntry};

const NUL: char = '\0';

impl FileListing {
    /// The relative paths a pack grab downloads for the album: in the first
    /// folder, in sorted order, whose audio files give every title a file of its
    /// own, the files the titles take and the folder's non-audio files, never an
    /// extra track. `None` when no folder holds the album.
    #[must_use]
    pub fn album_files(&self, expected: &ExpectedAlbum) -> Option<WantedFiles> {
        // Group every file by its parent directory (all path components but the
        // filename). A file directly under the root groups under "".
        let mut folders: BTreeMap<String, Vec<&TorrentFileEntry>> = BTreeMap::new();
        for entry in &self.files {
            let Some((_, dir)) = entry.path.split_last() else {
                continue;
            };
            folders.entry(dir.join("/")).or_default().push(entry);
        }
        folders
            .values()
            .find_map(|files| folder_album_files(files, expected).and_then(WantedFiles::new))
    }

    /// The relative path, under the torrent's root folder, of the first audio
    /// file in path order whose name gives `title` as the import agrees titles,
    /// every component a plain name. `None` for a single-file torrent, or when no
    /// such file names the track.
    #[must_use]
    pub fn track_file(&self, title: &str) -> Option<String> {
        if self.single_file {
            return None;
        }
        let title = SlotTitle::new(title);
        self.files
            .iter()
            .filter(|entry| audio_name(entry).is_some_and(|name| title.named_by_file_name(name)))
            // Metainfo paths are untrusted: a component that is not one plain name
            // would point the import outside the download.
            .filter(|entry| {
                entry.path.iter().all(|component| {
                    cider_download::is_bare_name(component) && !component.contains(NUL)
                })
            })
            .map(TorrentFileEntry::relative_path)
            .min()
    }

    /// Whether the torrent's audio files, across every folder, give every title a
    /// file of its own, a file naming another version taking none; extra files are
    /// allowed. An empty tracklist is never held.
    #[must_use]
    pub fn holds_album(&self, expected: &ExpectedAlbum) -> bool {
        let audio_names: Vec<&str> = self.files.iter().filter_map(audio_name).collect();
        super::taken_files(expected, &audio_names).is_some()
    }
}

fn audio_name(entry: &TorrentFileEntry) -> Option<&str> {
    entry
        .path
        .last()
        .map(String::as_str)
        .filter(|name| file_tier(name, None).is_some())
}

fn folder_album_files(
    files: &[&TorrentFileEntry],
    expected: &ExpectedAlbum,
) -> Option<Vec<String>> {
    let (audio, names): (Vec<usize>, Vec<&str>) = files
        .iter()
        .enumerate()
        .filter_map(|(pos, entry)| audio_name(entry).map(|name| (pos, name)))
        .unzip();
    super::taken_files(expected, &names).map(|taken| {
        let taken: BTreeSet<usize> = taken.into_iter().map(|idx| audio[idx]).collect();
        files
            .iter()
            .enumerate()
            .filter(|(pos, entry)| taken.contains(pos) || audio_name(entry).is_none())
            .map(|(_, entry)| entry.relative_path())
            .collect()
    })
}

#[cfg(test)]
mod tests;
