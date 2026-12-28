use std::time::Duration;

use cider_common::redact;
use cider_core::MbId;
use cider_mediaserver::{AlbumEntry, GreyCopy, KnownCover, PictureSize, PlexClient, PlexError};

const ARCHIVE: &str = "https://coverartarchive.org";
// The archive's largest sized picture, never drawn larger than the original.
const FRONT_PICTURE: &str = "front-1200";

// A cover at least this wide is left alone, and one narrower replaces none.
const WIDE_ENOUGH: u32 = 500;

// Two covers less alike than this show different pictures: a label's photo, say, or another edition's sleeve.
const SAME_PICTURE: f64 = 0.7;

// More than any album was seen to have (8); each costs Plex a fetch from the web.
const COVERS_MEASURED: usize = 12;

/// What became of an entry's cover.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sharpened {
    SharpEnough,
    Changed,
    /// Every source was asked and none had a sharper one.
    NoneSharper,
    /// None was put up, and Plex got no answer from the archive.
    ArchiveFailed,
}

enum Shown {
    Nothing,
    Small { width: u32, grey: GreyCopy },
}

enum Cover {
    Known(KnownCover),
    // The address of the archive's front picture.
    Archived(String),
}

impl Cover {
    fn picture(&self) -> &str {
        match self {
            Self::Known(cover) => &cover.picture,
            Self::Archived(address) => address,
        }
    }
}

struct Candidate {
    cover: Cover,
    // How alike to the cover shown, in whole tenths; 0 beside none.
    likeness: f64,
    width: u32,
}

/// Give `entry`, when it shows a narrow cover, the sharper copy of the same
/// picture among the covers Plex knows and the archive's front picture of
/// `release_group`; one that shows none gets the archive's, else the first wide
/// one Plex knows. Plex is given `covers_come_in` to ask its online sources.
///
/// # Errors
/// [`PlexError`] when a request to Plex fails, but for the picture of a cover it
/// only knows of, which is passed over, and for what the archive did not answer.
pub async fn sharpen(
    plex: &PlexClient,
    entry: &AlbumEntry,
    release_group: Option<&MbId>,
    covers_come_in: Duration,
) -> Result<Sharpened, PlexError> {
    let shown = match &entry.cover {
        Some(cover) => shown_small(plex, cover).await?,
        None => Some(Shown::Nothing),
    };
    let Some(shown) = shown else {
        return Ok(Sharpened::SharpEnough);
    };
    plex.other_covers(entry).await?;
    let (archived, ()) = tokio::join!(
        archived(plex, release_group, &shown),
        tokio::time::sleep(covers_come_in),
    );
    let archive_answered = archived.is_ok();
    let archived = archived.unwrap_or_else(|err| {
        log_unanswered(entry, &err);
        None
    });
    let known = plex.other_covers(entry).await?;
    match best(plex, &shown, archived, known).await {
        Some(Cover::Known(cover)) => plex.choose_cover(entry, &cover).await?,
        Some(Cover::Archived(address)) => {
            if let Err(err) = plex.fetch_cover(entry, &address).await {
                log_unanswered(entry, &err);
                return Ok(Sharpened::ArchiveFailed);
            }
        }
        None if archive_answered => return Ok(Sharpened::NoneSharper),
        None => return Ok(Sharpened::ArchiveFailed),
    }
    Ok(Sharpened::Changed)
}

// `None` for a wide cover, and for one that cannot be read, which is not known to be narrow.
async fn shown_small(plex: &PlexClient, cover: &str) -> Result<Option<Shown>, PlexError> {
    let Some(width) = width_of(&plex.picture(cover).await?).filter(|width| *width < WIDE_ENOUGH)
    else {
        return Ok(None);
    };
    let grey = GreyCopy::read(&plex.small_picture(cover).await?);
    Ok(grey.map(|grey| Shown::Small { width, grey }))
}

// `None` when the archive has no such front picture, or the album no release group.
async fn archived(
    plex: &PlexClient,
    release_group: Option<&MbId>,
    shown: &Shown,
) -> Result<Option<Candidate>, PlexError> {
    let Some(release_group) = release_group else {
        return Ok(None);
    };
    let address = format!(
        "{ARCHIVE}/release-group/{}/{FRONT_PICTURE}",
        release_group.as_str(),
    );
    match sharper(plex, Cover::Archived(address), shown).await {
        Err(PlexError::NotFound { .. }) => Ok(None),
        answered => answered,
    }
}

async fn best(
    plex: &PlexClient,
    shown: &Shown,
    archived: Option<Candidate>,
    known: Vec<KnownCover>,
) -> Option<Cover> {
    let is_first_enough = matches!(shown, Shown::Nothing);
    let mut best = archived;
    for cover in known.into_iter().take(COVERS_MEASURED) {
        if is_first_enough && best.is_some() {
            break;
        }
        // One whose picture Plex cannot hand over is passed over.
        let candidate = sharper(plex, Cover::Known(cover), shown)
            .await
            .ok()
            .flatten();
        // Of two as alike and as wide the later wins, so one Plex knows before the archive's.
        best = best.into_iter().chain(candidate).max_by(|one, other| {
            one.likeness
                .total_cmp(&other.likeness)
                .then(one.width.cmp(&other.width))
        });
    }
    best.map(|candidate| candidate.cover)
}

// `None` when `cover` is too narrow to take the place of what is shown, or another picture.
async fn sharper(
    plex: &PlexClient,
    cover: Cover,
    shown: &Shown,
) -> Result<Option<Candidate>, PlexError> {
    let width = width_of(&plex.picture(cover.picture()).await?);
    let Some(width) = width.filter(|width| is_sharper(*width, shown)) else {
        return Ok(None);
    };
    let likeness = match shown {
        Shown::Nothing => Some(0.0),
        Shown::Small { grey, .. } => GreyCopy::read(&plex.small_picture(cover.picture()).await?)
            .map(|small| small.likeness(grey))
            .filter(|likeness| SAME_PICTURE <= *likeness)
            .map(|likeness| (likeness * 10.0).round()),
    };
    Ok(likeness.map(|likeness| Candidate {
        cover,
        likeness,
        width,
    }))
}

fn width_of(picture: &[u8]) -> Option<u32> {
    PictureSize::read(picture).map(|size| size.width)
}

// A third wider than the cover shown, or the swap is hardly seen.
const fn is_sharper(width: u32, shown: &Shown) -> bool {
    let shown = match shown {
        Shown::Nothing => 0,
        Shown::Small { width, .. } => *width,
    };
    WIDE_ENOUGH <= width && shown.saturating_mul(4) <= width.saturating_mul(3)
}

fn log_unanswered(entry: &AlbumEntry, err: &PlexError) {
    tracing::debug!(
        entry = entry.key,
        error = %redact::log_excerpt(&err.to_string()),
        "Plex got no cover from the Cover Art Archive; the album is asked about again",
    );
}
