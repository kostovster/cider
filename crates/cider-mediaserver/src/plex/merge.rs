use std::cmp::Reverse;
use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use cider_common::redact;
use cider_core::MediaType;
use cider_http::error;
use serde::Deserialize;
use url::Url;

use crate::{PlexClient, PlexError};

use super::history::MediaContainer;
use super::{DirectoryRow, PROVIDER, SEGMENT_LIBRARY, SEGMENT_SECTIONS};

pub(super) const SEGMENT_ALL: &str = "all";
pub(super) const SEGMENT_METADATA: &str = "metadata";
const SEGMENT_CHILDREN: &str = "children";
const SEGMENT_MERGE: &str = "merge";
pub(super) const QUERY_TYPE: &str = "type";
// Plex's search type code for an album.
pub(super) const TYPE_ALBUM: &str = "9";
const QUERY_FILE: &str = "file";
const QUERY_IDS: &str = "ids";
// More than any album was seen to have (11), so one request reads a folder's.
const ENTRIES_PER_PAGE: u64 = 100;
// No folder comes near a thousand entries, and a server that never ends its pages is not read for ever.
const PAGES_READ: usize = 10;

/// An album cider holds: its title, and the path of each of its files relative
/// to the library root folder it lies under.
#[derive(Debug)]
pub struct HeldAlbum {
    title: String,
    files: HashSet<PathBuf>,
}

impl HeldAlbum {
    /// The album titled `title` whose files lie at `files`, each read relative
    /// to the deepest of `roots` it lies under; a file under no root is left out.
    #[must_use]
    pub fn new<F>(title: String, files: &[F], roots: &[PathBuf]) -> Self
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
        Self { title, files }
    }

    // What Plex finds the files of each folder by. A comma means "or" to it and
    // cannot be written otherwise, so a folder's longest piece between commas is asked for.
    fn folder_texts(&self) -> BTreeSet<String> {
        self.files
            .iter()
            .filter_map(|file| file.parent())
            .filter_map(|folder| {
                format!("/{}/", folder.display())
                    .split(',')
                    .max_by_key(|piece| piece.len())
                    .map(ToOwned::to_owned)
            })
            .collect()
    }

    fn holds_every(&self, tracks: &[TrackRow], locations: &[PathBuf]) -> bool {
        !tracks.is_empty()
            && tracks.iter().all(|track| {
                let mut files = track
                    .media
                    .iter()
                    .flat_map(|media| &media.parts)
                    .map(|part| part.file.as_deref())
                    .peekable();
                files.peek().is_some()
                    && files
                        .all(|file| file.is_some_and(|file| self.holds(Path::new(file), locations)))
            })
    }

    fn holds(&self, plex_file: &Path, locations: &[PathBuf]) -> bool {
        locations.iter().any(|location| {
            plex_file
                .strip_prefix(location)
                .is_ok_and(|relative| self.files.contains(relative))
        })
    }
}

pub(super) struct WholeEntry {
    pub key: String,
    /// How many others were just merged into it.
    pub merged: usize,
}

impl PlexClient {
    /// Ask Plex to merge the split album entries of each of `albums`, best-effort.
    ///
    /// Album by album, each under `timeout`, the entries in the album's folders
    /// whose every track is a file of the album merge into the one with the most
    /// tracks, among those with a locked field when there is one. A failure or
    /// timeout logs one `warn!` and the next album is still asked, a sent merge
    /// one `debug!`, each naming `site`; no music section sends nothing.
    pub async fn merge_split_albums(
        &self,
        albums: &[HeldAlbum],
        timeout: Duration,
        site: &'static str,
    ) {
        let Some(section) = self.config.sections.section_for(MediaType::Music) else {
            return;
        };
        if albums.is_empty() {
            return;
        }
        if let Some(locations) = self.music_locations(section, timeout, site).await {
            for album in albums {
                self.merge_reported(section, &locations, album, timeout, site)
                    .await;
            }
        }
    }

    async fn music_locations(
        &self,
        section: &str,
        timeout: Duration,
        site: &'static str,
    ) -> Option<Vec<PathBuf>> {
        match tokio::time::timeout(timeout, self.section_locations(section)).await {
            Ok(Ok(locations)) => Some(locations),
            Ok(Err(err)) => {
                tracing::warn!(
                    provider = PROVIDER,
                    site,
                    error = %redact::log_excerpt(&err.to_string()),
                    "plex music section could not be read; no album entries merged (non-fatal)",
                );
                None
            }
            Err(_elapsed) => {
                tracing::warn!(
                    provider = PROVIDER,
                    site,
                    timeout_secs = timeout.as_secs_f64(),
                    "plex music section read timed out; no album entries merged (non-fatal)",
                );
                None
            }
        }
    }

    async fn merge_reported(
        &self,
        section: &str,
        locations: &[PathBuf],
        album: &HeldAlbum,
        timeout: Duration,
        site: &'static str,
    ) {
        let merge = self.whole_entry(section, locations, album);
        match tokio::time::timeout(timeout, merge).await {
            Ok(Ok(Some(WholeEntry { key, merged }))) if 0 < merged => {
                tracing::debug!(
                    provider = PROVIDER,
                    album = %album.title,
                    site,
                    kept = key.as_str(),
                    merged,
                    "plex album entries merged",
                );
            }
            Ok(Ok(_)) => {}
            Ok(Err(err)) => {
                tracing::warn!(
                    provider = PROVIDER,
                    album = %album.title,
                    site,
                    error = %redact::log_excerpt(&err.to_string()),
                    "plex album entries could not be merged (non-fatal)",
                );
            }
            Err(_elapsed) => {
                tracing::warn!(
                    provider = PROVIDER,
                    album = %album.title,
                    site,
                    timeout_secs = timeout.as_secs_f64(),
                    "plex album entry merge timed out (non-fatal)",
                );
            }
        }
    }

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

    async fn album_entries(
        &self,
        section: &str,
        album: &HeldAlbum,
    ) -> Result<Vec<String>, PlexError> {
        let mut found = Vec::new();
        for text in album.folder_texts() {
            let mut url =
                self.endpoint_url(&[SEGMENT_LIBRARY, SEGMENT_SECTIONS, section, SEGMENT_ALL]);
            url.query_pairs_mut()
                .append_pair(QUERY_TYPE, TYPE_ALBUM)
                .append_pair(QUERY_FILE, &text);
            for key in self.entry_keys(&url).await? {
                let is_id = !key.is_empty() && key.bytes().all(|byte| byte.is_ascii_digit());
                if is_id && !found.contains(&key) {
                    found.push(key);
                }
            }
        }
        Ok(found)
    }

    async fn entry_keys(&self, url: &Url) -> Result<Vec<String>, PlexError> {
        let mut keys = Vec::new();
        let mut start = 0;
        for _page in 0..PAGES_READ {
            let page = self
                .fetch_page::<EntryRow>(url, start, ENTRIES_PER_PAGE)
                .await?;
            start += u64::try_from(page.rows.len()).unwrap_or(u64::MAX);
            let known = keys.len();
            for key in page.rows.into_iter().filter_map(|row| row.rating_key) {
                if !keys.contains(&key) {
                    keys.push(key);
                }
            }
            // A server that takes no start answers the same page each time.
            if keys.len() == known || page.total <= start {
                break;
            }
        }
        Ok(keys)
    }

    async fn entry_tracks(&self, key: &str) -> Result<Vec<TrackRow>, PlexError> {
        let url = self.endpoint_url(&[SEGMENT_LIBRARY, SEGMENT_METADATA, key, SEGMENT_CHILDREN]);
        let container: MediaContainer<TrackRow> = self.fetch_container(&url, &[]).await?;
        Ok(container.metadata)
    }

    async fn merge_entries(&self, kept: &str, others: &[String]) -> Result<(), PlexError> {
        let mut url = self.endpoint_url(&[SEGMENT_LIBRARY, SEGMENT_METADATA, kept, SEGMENT_MERGE]);
        url.query_pairs_mut()
            .append_pair(QUERY_IDS, &others.join(","));
        self.run(|| async { error::send_ok(self.http.put(url.clone())).await.map(drop) })
            .await
            .map_err(|err| super::map_http_error(err, url.path()))
    }

    /// The entry Plex shows of `album` in `section`, whose folders are
    /// `locations`, split ones merged into it first; `None` when it shows none.
    pub(super) async fn whole_entry(
        &self,
        section: &str,
        locations: &[PathBuf],
        album: &HeldAlbum,
    ) -> Result<Option<WholeEntry>, PlexError> {
        let mut whole = Vec::new();
        for key in self.album_entries(section, album).await? {
            let tracks = self.entry_tracks(&key).await?;
            if album.holds_every(&tracks, locations) {
                whole.push((key, tracks.len()));
            }
        }
        if 1 < whole.len() {
            self.join(whole).await.map(Some)
        } else {
            let only = whole.into_iter().next();
            Ok(only.map(|(key, _)| WholeEntry { key, merged: 0 }))
        }
    }

    // A merge keeps what the kept entry shows and drops what the others do, so
    // one with a locked field is kept: that field may be a person's.
    async fn join(&self, split: Vec<(String, usize)>) -> Result<WholeEntry, PlexError> {
        debug_assert!(1 < split.len(), "one entry is not joined to itself");
        let mut ranked = Vec::with_capacity(split.len());
        for (key, tracks) in split {
            let is_locked = self.has_a_locked_field(&key).await?;
            ranked.push(((Reverse(is_locked), Reverse(tracks)), key));
        }
        // A stable sort keeps Plex's order among equals.
        ranked.sort_by_key(|(rank, _)| *rank);
        let mut others: Vec<String> = ranked.into_iter().map(|(_, key)| key).collect();
        let key = others.remove(0);
        self.merge_entries(&key, &others).await?;
        Ok(WholeEntry {
            key,
            merged: others.len(),
        })
    }

    async fn has_a_locked_field(&self, key: &str) -> Result<bool, PlexError> {
        let url = self.endpoint_url(&[SEGMENT_LIBRARY, SEGMENT_METADATA, key]);
        let container: MediaContainer<LockRow> = self.fetch_container(&url, &[]).await?;
        Ok(container
            .metadata
            .iter()
            .flat_map(|row| &row.fields)
            .any(|field| field.locked))
    }
}

// Every field is optional so a partial row is skipped rather than failing the listing.
#[derive(Debug, Deserialize)]
struct EntryRow {
    #[serde(default, rename = "ratingKey")]
    rating_key: Option<String>,
}

#[derive(Debug, Deserialize)]
struct LockRow {
    #[serde(default, rename = "Field")]
    fields: Vec<FieldRow>,
}

#[derive(Debug, Deserialize)]
pub(super) struct FieldRow {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub locked: bool,
}

#[derive(Debug, Deserialize)]
struct TrackRow {
    #[serde(default, rename = "Media")]
    media: Vec<MediaRow>,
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

#[cfg(test)]
mod test;
