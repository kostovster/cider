use std::path::PathBuf;

use cider_common::redact;
use cider_core::MediaType;
use cider_http::error;
use serde::Deserialize;

use crate::{PlexClient, PlexError};

use super::history::MediaContainer;
use super::merge::{
    FieldRow, HeldAlbum, QUERY_TYPE, SEGMENT_ALL, SEGMENT_METADATA, TYPE_ALBUM, WholeEntry,
};
use super::{SEGMENT_COLON, SEGMENT_LIBRARY, SEGMENT_SECTIONS};

const SEGMENT_POSTERS: &str = "posters";
const SEGMENT_POSTER: &str = "poster";
const SEGMENT_PHOTO: &str = "photo";
const SEGMENT_TRANSCODE: &str = "transcode";
const QUERY_ID: &str = "id";
const QUERY_URL: &str = "url";
// Plex hands a picture over in its own size up to this one, never drawn larger.
const WHOLE_PICTURE: [(&str, &str); 4] = [
    ("width", "2000"),
    ("height", "2000"),
    ("minSize", "1"),
    ("upscale", "0"),
];
// The whole of a picture in at most 32 pixels a side, three bytes a pixel.
const SMALL_PICTURE: [(&str, &str); 5] = [
    ("width", "32"),
    ("height", "32"),
    ("minSize", "0"),
    ("upscale", "1"),
    ("format", "ppm"),
];
const FIELD_COVER: &str = "thumb";

/// The music section cider refreshes on the Plex server: its id and the folders
/// it reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MusicSection {
    id: String,
    locations: Vec<PathBuf>,
}

/// A field of an album entry that holds a list of names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TagField {
    Genre,
    Style,
}

impl TagField {
    /// Every such field, in the order they are read and written.
    pub const ALL: [Self; 2] = [Self::Genre, Self::Style];

    const fn name(self) -> &'static str {
        match self {
            Self::Genre => "genre",
            Self::Style => "style",
        }
    }
}

/// What an entry shows in one [`TagField`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tags {
    pub names: Vec<String>,
    /// Whether Plex leaves the field as it stands whatever it reads elsewhere.
    pub locked: bool,
}

/// The one entry Plex shows of an album.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbumEntry {
    /// Plex's id of the entry.
    pub key: String,
    pub genre: Tags,
    pub style: Tags,
    /// The cover it shows, as [`PlexClient::picture`] takes it; `None` also when
    /// it shows its artist's picture for want of one.
    pub cover: Option<String>,
    pub cover_locked: bool,
}

impl AlbumEntry {
    #[must_use]
    pub const fn tags(&self, field: TagField) -> &Tags {
        match field {
            TagField::Genre => &self.genre,
            TagField::Style => &self.style,
        }
    }
}

/// A cover Plex lists for an entry, one of the web or one it stores.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownCover {
    /// Its picture, as [`PlexClient::picture`] takes it.
    pub picture: String,
    // What it is chosen by: Plex refuses the picture's name for a cover it stores.
    identity: String,
}

impl KnownCover {
    /// Where the cover comes from, fit for a log line: the host of one of the
    /// web, else what kind of a stored one it is.
    #[must_use]
    pub fn origin(&self) -> String {
        redact::redact_url_to_origin(&self.identity)
    }
}

impl PlexClient {
    /// The music section, or `None` when none is configured.
    ///
    /// # Errors
    /// [`PlexError`] when the server's sections cannot be read.
    pub async fn music_section(&self) -> Result<Option<MusicSection>, PlexError> {
        match self.config.sections.section_for(MediaType::Music) {
            Some(id) => Ok(Some(MusicSection {
                id: id.to_owned(),
                locations: self.section_locations(id).await?,
            })),
            None => Ok(None),
        }
    }

    /// The entry Plex shows of `album`: the one whose every track is a file of
    /// it, split ones merged first; `None` when it shows none.
    ///
    /// # Errors
    /// [`PlexError`] when a request fails.
    pub async fn album_entry(
        &self,
        section: &MusicSection,
        album: &HeldAlbum,
    ) -> Result<Option<AlbumEntry>, PlexError> {
        let Some(WholeEntry { key, .. }) = self
            .whole_entry(&section.id, &section.locations, album)
            .await?
        else {
            return Ok(None);
        };
        let url = self.endpoint_url(&[SEGMENT_LIBRARY, SEGMENT_METADATA, &key]);
        let container: MediaContainer<LookRow> = self.fetch_container(&url, &[]).await?;
        Ok(container
            .metadata
            .into_iter()
            .next()
            .map(|row| row.into_entry(key)))
    }

    /// Make `names` the names each of `fields` of `entry` shows, in place of
    /// those it shows now, and lock those fields.
    ///
    /// # Errors
    /// [`PlexError`] when the request fails.
    pub async fn write_tags(
        &self,
        section: &MusicSection,
        entry: &AlbumEntry,
        fields: &[TagField],
        names: &[String],
    ) -> Result<(), PlexError> {
        let mut url =
            self.endpoint_url(&[SEGMENT_LIBRARY, SEGMENT_SECTIONS, &section.id, SEGMENT_ALL]);
        {
            let mut query = url.query_pairs_mut();
            query
                .append_pair(QUERY_TYPE, TYPE_ALBUM)
                .append_pair(QUERY_ID, &entry.key);
            for field in fields {
                let name = field.name();
                for (place, tag) in names.iter().enumerate() {
                    query.append_pair(&format!("{name}[{place}].tag.tag"), tag);
                }
                let gone = listed(entry.tags(*field).names.iter().filter(|shown| {
                    !names
                        .iter()
                        .any(|kept| kept.to_lowercase() == shown.to_lowercase())
                }));
                if !gone.is_empty() {
                    query.append_pair(&format!("{name}[].tag.tag-"), &gone);
                }
                query.append_pair(&format!("{name}.locked"), "1");
            }
        }
        self.run(|| async { error::send_ok(self.http.put(url.clone())).await.map(drop) })
            .await
            .map_err(|err| super::map_http_error(err, url.path()))
    }

    /// The covers Plex knows for `entry` beside the one it shows. The first answer
    /// after a while can be short: Plex goes on to ask its online sources and
    /// lists more some seconds later.
    ///
    /// # Errors
    /// [`PlexError`] when the request fails.
    pub async fn other_covers(&self, entry: &AlbumEntry) -> Result<Vec<KnownCover>, PlexError> {
        let url = self.endpoint_url(&[
            SEGMENT_LIBRARY,
            SEGMENT_METADATA,
            &entry.key,
            SEGMENT_POSTERS,
        ]);
        let container: MediaContainer<PosterRow> = self.fetch_container(&url, &[]).await?;
        Ok(container
            .metadata
            .into_iter()
            .filter(|row| !row.selected)
            .filter_map(|row| {
                Some(KnownCover {
                    picture: row.key.filter(|key| !key.is_empty())?,
                    identity: row.rating_key.filter(|key| !key.is_empty())?,
                })
            })
            .collect())
    }

    /// The bytes of `picture`, a picture as Plex names it or the web address of
    /// one, handed over by Plex in the picture's own size, 2000 pixels a side at
    /// most.
    ///
    /// # Errors
    /// [`PlexError::NotFound`] when there is no such picture, another
    /// [`PlexError`] when the request fails or the picture is too large.
    pub async fn picture(&self, picture: &str) -> Result<Vec<u8>, PlexError> {
        self.transcoded(picture, &WHOLE_PICTURE).await
    }

    /// The picture [`Self::picture`] hands over, as [`crate::SmallCopy::read`]
    /// takes it.
    ///
    /// # Errors
    /// As [`Self::picture`].
    pub async fn small_picture(&self, picture: &str) -> Result<Vec<u8>, PlexError> {
        self.transcoded(picture, &SMALL_PICTURE).await
    }

    async fn transcoded(
        &self,
        picture: &str,
        shape: &[(&str, &str)],
    ) -> Result<Vec<u8>, PlexError> {
        let mut url = self.endpoint_url(&[SEGMENT_PHOTO, SEGMENT_COLON, SEGMENT_TRANSCODE]);
        url.query_pairs_mut()
            .append_pair(QUERY_URL, picture)
            .extend_pairs(shape);
        self.run(|| async {
            let answer = error::send_ok(self.http.get(url.clone())).await?;
            error::read_body_capped(answer).await
        })
        .await
        .map_err(|err| super::map_http_error(err, url.path()))
    }

    /// Have `entry` show `cover`, one of those just listed for it; Plex locks it.
    ///
    /// # Errors
    /// [`PlexError`] when the request fails.
    pub async fn choose_cover(
        &self,
        entry: &AlbumEntry,
        cover: &KnownCover,
    ) -> Result<(), PlexError> {
        let mut url = self.endpoint_url(&[
            SEGMENT_LIBRARY,
            SEGMENT_METADATA,
            &entry.key,
            SEGMENT_POSTER,
        ]);
        url.query_pairs_mut()
            .append_pair(QUERY_URL, &cover.identity);
        self.run(|| async { error::send_ok(self.http.put(url.clone())).await.map(drop) })
            .await
            .map_err(|err| super::map_http_error(err, url.path()))
    }

    /// Have Plex fetch the picture at the web address `address` and show it as
    /// `entry`'s cover; Plex locks it.
    ///
    /// # Errors
    /// [`PlexError`] when the request fails, or Plex gets no picture there.
    pub async fn fetch_cover(&self, entry: &AlbumEntry, address: &str) -> Result<(), PlexError> {
        let mut url = self.endpoint_url(&[
            SEGMENT_LIBRARY,
            SEGMENT_METADATA,
            &entry.key,
            SEGMENT_POSTERS,
        ]);
        url.query_pairs_mut().append_pair(QUERY_URL, address);
        self.run(|| async { error::send_ok(self.http.post(url.clone())).await.map(drop) })
            .await
            .map_err(|err| super::map_http_error(err, url.path()))
    }
}

// Plex takes the list apart at its commas and decodes each name.
fn listed<'names>(names: impl Iterator<Item = &'names String>) -> String {
    names
        .map(|name| name.replace('%', "%25").replace(',', "%2C"))
        .collect::<Vec<_>>()
        .join(",")
}

// Every field is optional so an entry that lacks one still reads.
#[derive(Debug, Deserialize)]
struct LookRow {
    #[serde(default, rename = "Genre")]
    genres: Vec<TagRow>,
    #[serde(default, rename = "Style")]
    styles: Vec<TagRow>,
    #[serde(default, rename = "Field")]
    fields: Vec<FieldRow>,
    #[serde(default)]
    thumb: Option<String>,
    // The artist's picture, which Plex also names as `thumb` of an album without a cover.
    #[serde(default, rename = "parentThumb")]
    parent_thumb: Option<String>,
}

impl LookRow {
    fn into_entry(self, key: String) -> AlbumEntry {
        let locked = |name: &str| {
            self.fields
                .iter()
                .any(|field| field.locked && field.name.as_deref() == Some(name))
        };
        let tags = |rows: &[TagRow], field: TagField| Tags {
            names: rows.iter().filter_map(|row| row.tag.clone()).collect(),
            locked: locked(field.name()),
        };
        AlbumEntry {
            key,
            genre: tags(&self.genres, TagField::Genre),
            style: tags(&self.styles, TagField::Style),
            cover_locked: locked(FIELD_COVER),
            cover: self
                .thumb
                .filter(|thumb| !thumb.is_empty() && self.parent_thumb.as_ref() != Some(thumb)),
        }
    }
}

#[derive(Debug, Deserialize)]
struct TagRow {
    #[serde(default)]
    tag: Option<String>,
}

#[derive(Debug, Deserialize)]
struct PosterRow {
    #[serde(default)]
    key: Option<String>,
    #[serde(default, rename = "ratingKey")]
    rating_key: Option<String>,
    #[serde(default)]
    selected: bool,
}

#[cfg(test)]
mod test;
