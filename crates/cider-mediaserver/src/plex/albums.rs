use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::{PlexClient, PlexError};

use super::history::MediaContainer;
use super::{DirectoryRow, SEGMENT_LIBRARY, SEGMENT_SECTIONS};

pub const SEGMENT_METADATA: &str = "metadata";
const SEGMENT_SEARCH: &str = "search";
const SEGMENT_CHILDREN: &str = "children";
const QUERY_TYPE: &str = "type";
const QUERY_TITLE: &str = "title";
// Plex's search type codes.
const TYPE_ARTIST: &str = "8";
const TYPE_ALBUM: &str = "9";

/// An album cider holds: its title, its artist's name, and the path of each of
/// its files relative to the library root folder it lies under.
#[derive(Debug)]
pub struct HeldAlbum {
    title: String,
    artist: String,
    files: HashSet<PathBuf>,
}

impl HeldAlbum {
    /// The album titled `title` by `artist` whose files lie at `files`, each
    /// read relative to the deepest of `roots` it lies under; a file under no
    /// root is left out.
    #[must_use]
    pub fn new<F>(title: String, artist: String, files: &[F], roots: &[PathBuf]) -> Self
    where
        F: AsRef<Path>,
    {
        let files = files
            .iter()
            .filter_map(|file| {
                roots
                    .iter()
                    .filter_map(|root| file.as_ref().strip_prefix(root).ok())
                    .min_by_key(|relative| relative.components().count())
                    .map(Path::to_path_buf)
            })
            .collect();
        Self {
            title,
            artist,
            files,
        }
    }

    pub(super) fn title(&self) -> &str {
        &self.title
    }

    pub(super) fn artist(&self) -> &str {
        &self.artist
    }

    /// The album's file at `plex_file`, a path as Plex names it, read relative
    /// to one of the section's `locations`.
    pub(super) fn file_at(&self, plex_file: &Path, locations: &[PathBuf]) -> Option<&Path> {
        locations.iter().find_map(|location| {
            plex_file
                .strip_prefix(location)
                .ok()
                .and_then(|relative| self.files.get(relative))
                .map(PathBuf::as_path)
        })
    }

    pub(super) fn file_count(&self) -> usize {
        self.files.len()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MusicEntry {
    Artist,
    Album,
}

impl MusicEntry {
    const fn code(self) -> &'static str {
        match self {
            Self::Artist => TYPE_ARTIST,
            Self::Album => TYPE_ALBUM,
        }
    }
}

// Every field is optional, so each reader decides about a partial row: the merge of split
// entries skips one with no usable key, a title's lookup fails on it.
#[derive(Debug, Deserialize)]
pub struct EntryRow {
    #[serde(default, rename = "ratingKey")]
    pub rating_key: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default, rename = "parentRatingKey")]
    pub parent_rating_key: Option<String>,
    #[serde(default, rename = "parentTitle")]
    pub parent_title: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct TrackRow {
    #[serde(default, rename = "Media")]
    media: Vec<MediaRow>,
}

impl TrackRow {
    /// Each file the track plays from, `None` for a part that names none.
    pub fn files(&self) -> impl Iterator<Item = Option<&Path>> + use<'_> {
        self.media
            .iter()
            .flat_map(|media| &media.parts)
            .map(|part| part.file.as_deref().map(Path::new))
    }
}

#[derive(Debug, Deserialize)]
struct MediaRow {
    #[serde(default, rename = "Part")]
    parts: Vec<PartRow>,
}

#[derive(Debug, Deserialize)]
struct PartRow {
    #[serde(default)]
    file: Option<String>,
}

/// Whether `key` can name an item: it becomes a path segment, and part of an
/// address a browser opens.
pub fn is_item_key(key: &str) -> bool {
    !key.is_empty() && key.bytes().all(|byte| byte.is_ascii_digit())
}

impl PlexClient {
    pub(super) async fn section_locations(&self, section: &str) -> Result<Vec<PathBuf>, PlexError> {
        let url = self.endpoint_url(&[SEGMENT_LIBRARY, SEGMENT_SECTIONS]);
        let container: MediaContainer<DirectoryRow> = self.fetch_container(&url, &[]).await?;
        Ok(container
            .directories
            .into_iter()
            .filter(|row| row.key.as_deref() == Some(section))
            .flat_map(|row| row.locations)
            .filter_map(|location| location.path.map(PathBuf::from))
            .collect())
    }

    /// The section's entries of a kind whose title contains `title`.
    pub(super) async fn search_music(
        &self,
        section: &str,
        kind: MusicEntry,
        title: &str,
    ) -> Result<Vec<EntryRow>, PlexError> {
        let mut url =
            self.endpoint_url(&[SEGMENT_LIBRARY, SEGMENT_SECTIONS, section, SEGMENT_SEARCH]);
        url.query_pairs_mut()
            .append_pair(QUERY_TYPE, kind.code())
            .append_pair(QUERY_TITLE, title);
        let container: MediaContainer<EntryRow> = self.fetch_container(&url, &[]).await?;
        Ok(container.metadata)
    }

    pub(super) async fn entry_tracks(&self, key: &str) -> Result<Vec<TrackRow>, PlexError> {
        debug_assert!(is_item_key(key), "precondition: the key names an item");
        let url = self.endpoint_url(&[SEGMENT_LIBRARY, SEGMENT_METADATA, key, SEGMENT_CHILDREN]);
        let container: MediaContainer<TrackRow> = self.fetch_container(&url, &[]).await?;
        Ok(container.metadata)
    }
}
