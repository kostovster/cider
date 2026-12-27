use std::time::Duration;

use bytes::Bytes;
use cider_api::ArtworkCache;
use cider_common::error::CiderError;
use cider_core::MbId;
use cider_mediaserver::{AlbumEntry, PictureSize, PlexClient, PlexError};

const ARCHIVE: &str = "https://coverartarchive.org";
// The archive's largest sized picture, never drawn larger than the original.
const FRONT_PICTURE: &str = "front-1200";

// A cover at least this wide is left alone, and one narrower replaces none.
const WIDE_ENOUGH: u32 = 500;

// Plex asks its online sources once a list is read and lists what they answer some seconds later.
const COVERS_COME_IN: Duration = Duration::from_secs(5);

// More than any album was seen to have (8); each costs Plex a fetch from the web.
const COVERS_MEASURED: usize = 12;

/// Where sharper covers come from besides Plex's own list: the Cover Art Archive,
/// asked through the host list and the address guard of the artwork cider shows.
#[derive(Clone)]
pub struct CoverSources {
    artwork: ArtworkCache,
    archive: String,
    plex_lists_in: Duration,
}

impl CoverSources {
    pub fn new(artwork: ArtworkCache) -> Self {
        Self {
            artwork,
            archive: ARCHIVE.to_owned(),
            plex_lists_in: COVERS_COME_IN,
        }
    }

    #[cfg(test)]
    pub fn for_tests(artwork: ArtworkCache, archive: String) -> Self {
        Self {
            archive,
            plex_lists_in: Duration::from_millis(5),
            ..Self::new(artwork)
        }
    }

    // `None` when the archive has no front picture, or the album no release group.
    async fn archived(&self, release_group: Option<&MbId>) -> Result<Option<Bytes>, CiderError> {
        match release_group {
            Some(release_group) => {
                let url = format!(
                    "{}/release-group/{}/{FRONT_PICTURE}",
                    self.archive,
                    release_group.as_str(),
                );
                self.artwork.fetch_uncached(&url).await
            }
            None => Ok(None),
        }
    }
}

/// What became of an entry's cover.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sharpened {
    SharpEnough,
    Changed,
    /// Every source was asked and none had a sharper one.
    NoneSharper,
    /// None was found, and the archive did not answer.
    ArchiveFailed,
}

enum Source {
    Plex(String),
    Archive(Bytes),
}

/// Give `entry` the widest of the covers Plex knows and the archive's front
/// picture of `release_group`, when it shows a narrow cover or none.
///
/// # Errors
/// [`PlexError`] when a request to Plex fails, but for the picture of a cover it
/// only knows of: that cover is passed over.
pub async fn sharpen(
    plex: &PlexClient,
    sources: &CoverSources,
    entry: &AlbumEntry,
    release_group: Option<&MbId>,
) -> Result<Sharpened, PlexError> {
    let shown = match &entry.cover {
        Some(cover) => width_of(&plex.picture(cover).await?),
        None => Some(0),
    };
    // A picture whose size cannot be told is not known to be narrow.
    let Some(shown) = shown.filter(|&width| width < WIDE_ENOUGH) else {
        return Ok(Sharpened::SharpEnough);
    };
    plex.other_covers(entry).await?;
    let (front, ()) = tokio::join!(
        sources.archived(release_group),
        tokio::time::sleep(sources.plex_lists_in),
    );
    let archive_answered = front.is_ok();
    let mut found = Vec::new();
    if let Ok(Some(picture)) = front {
        found.push((width_of(&picture), Source::Archive(picture)));
    }
    let known = plex.other_covers(entry).await?;
    for cover in known.into_iter().take(COVERS_MEASURED) {
        if let Ok(picture) = plex.picture(&cover).await {
            found.push((width_of(&picture), Source::Plex(cover)));
        }
    }
    // Of several as wide the last wins, so one of Plex's own, which needs no upload.
    let widest = found
        .into_iter()
        .filter_map(|(width, source)| Some((width?, source)))
        .filter(|&(width, _)| is_sharper(width, shown))
        .max_by_key(|&(width, _)| width);
    match widest {
        Some((_width, Source::Plex(cover))) => plex.choose_cover(entry, &cover).await?,
        Some((_width, Source::Archive(picture))) => plex.upload_cover(entry, picture).await?,
        None if archive_answered => return Ok(Sharpened::NoneSharper),
        None => return Ok(Sharpened::ArchiveFailed),
    }
    Ok(Sharpened::Changed)
}

fn width_of(picture: &[u8]) -> Option<u32> {
    PictureSize::read(picture).map(|size| size.width)
}

// A third wider than the cover shown, or the swap is hardly seen.
const fn is_sharper(width: u32, shown: u32) -> bool {
    WIDE_ENOUGH <= width && shown.saturating_mul(4) <= width.saturating_mul(3)
}
