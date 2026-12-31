use std::time::Duration;

use cider_common::redact;
use cider_core::MbId;
use cider_mediaserver::{AlbumEntry, KnownCover, PictureSize, PlexClient, PlexError, SmallCopy};

const ARCHIVE: &str = "https://coverartarchive.org";
// The archive's largest sized picture, never drawn larger than the original.
const FRONT_PICTURE: &str = "front-1200";

// A cover at least this wide is left alone, and one narrower replaces none.
const WIDE_ENOUGH: u32 = 500;

// Two covers less alike than this show different pictures: a label's photo, say, or another edition's sleeve.
const SAME_PICTURE: f64 = 0.7;

// How far, of 255, a copy's colours may lie from those of the cover shown: of 264 replaced covers nine were dull, two of them told from good ones by this alone.
const COLOURS_AT_MOST_APART: f64 = 35.0;
// Colours this near are the cover's own, whatever the copy's strength: of the 264, the nearest of the nine lay at 19.6.
const COLOURS_ALIKE: f64 = 15.0;
// The part of the strength of the cover shown a copy further off must keep, or it is faded or darkened: of the 264, the other seven of the nine kept 0.64 to 0.87.
const STRENGTH_KEPT: f64 = 0.9;

// Copies are equally near in colour when as many whole ones of these lie between them and the cover shown.
const NEARNESS_STEP: f64 = 10.0;

// More than any album was seen to have (8); each costs Plex a fetch from the web.
const COVERS_MEASURED: usize = 12;

/// What became of an entry's cover.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sharpened {
    SharpEnough,
    Changed,
    /// Every source answered and none had a sharper one.
    NoneSharper,
    /// None was put up, and Plex got no answer for one or more.
    Unanswered,
}

enum Shown {
    Nothing,
    Small { width: u32, copy: SmallCopy },
}

#[derive(Clone, Copy)]
enum Cover<'cover> {
    Known(&'cover KnownCover),
    // The address of the archive's front picture.
    Archived(&'cover str),
}

impl<'cover> Cover<'cover> {
    const fn picture(self) -> &'cover str {
        match self {
            Self::Known(cover) => cover.picture.as_str(),
            Self::Archived(address) => address,
        }
    }

    fn origin(self) -> String {
        match self {
            Self::Known(cover) => cover.origin(),
            Self::Archived(address) => redact::redact_url_to_origin(address),
        }
    }
}

struct Candidate<'cover> {
    cover: Cover<'cover>,
    // How far its colours lie from those of the cover shown, in whole steps; 0 beside none.
    steps_apart: f64,
    width: u32,
}

struct Measured<'cover> {
    best: Option<Cover<'cover>>,
    all_answered: bool,
}

/// Give `entry`, when it shows a narrow cover, a sharper and no duller copy of
/// the same picture among the covers Plex knows and the archive's front picture
/// of `release_group`; one that shows none gets the archive's, else the first
/// wide one Plex knows. Plex is given `covers_come_in` to ask its online sources.
///
/// # Errors
/// [`PlexError`] when a request to Plex fails, but for one about the archive's
/// picture or the picture of a cover Plex offers: that one is passed over.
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
    let address = release_group.map(front_picture);
    plex.other_covers(entry).await?;
    let (archived, ()) = tokio::join!(
        archived(plex, entry, address.as_deref(), &shown),
        tokio::time::sleep(covers_come_in),
    );
    let known = plex.other_covers(entry).await?;
    let measured = best(plex, entry, &shown, archived, &known).await;
    match measured.best {
        Some(Cover::Known(cover)) => plex.choose_cover(entry, cover).await?,
        Some(cover @ Cover::Archived(address)) => {
            if let Err(err) = plex.fetch_cover(entry, address).await {
                log_unanswered(entry, cover, &err);
                return Ok(Sharpened::Unanswered);
            }
        }
        None if measured.all_answered => return Ok(Sharpened::NoneSharper),
        None => return Ok(Sharpened::Unanswered),
    }
    Ok(Sharpened::Changed)
}

// `None` for a wide cover, and for one that cannot be read, which is not known to be narrow.
async fn shown_small(plex: &PlexClient, cover: &str) -> Result<Option<Shown>, PlexError> {
    let Some(width) = width_of(&plex.picture(cover).await?).filter(|width| *width < WIDE_ENOUGH)
    else {
        return Ok(None);
    };
    let copy = SmallCopy::read(&plex.small_picture(cover).await?);
    Ok(copy.map(|copy| Shown::Small { width, copy }))
}

fn front_picture(release_group: &MbId) -> String {
    format!(
        "{ARCHIVE}/release-group/{}/{FRONT_PICTURE}",
        release_group.as_str(),
    )
}

async fn archived<'cover>(
    plex: &PlexClient,
    entry: &AlbumEntry,
    address: Option<&'cover str>,
    shown: &Shown,
) -> Result<Option<Candidate<'cover>>, PlexError> {
    match address {
        Some(address) => sharper(plex, entry, Cover::Archived(address), shown).await,
        None => Ok(None),
    }
}

async fn best<'cover>(
    plex: &PlexClient,
    entry: &AlbumEntry,
    shown: &Shown,
    archived: Result<Option<Candidate<'cover>>, PlexError>,
    known: &'cover [KnownCover],
) -> Measured<'cover> {
    let is_first_enough = matches!(shown, Shown::Nothing);
    let mut all_answered = archived.is_ok();
    let mut best = archived.ok().flatten();
    for cover in known.iter().take(COVERS_MEASURED) {
        if is_first_enough && best.is_some() {
            break;
        }
        match sharper(plex, entry, Cover::Known(cover), shown).await {
            // Of two as near and as wide the later wins, so one Plex knows before the archive's.
            Ok(candidate) => {
                best = best.into_iter().chain(candidate).max_by(|one, other| {
                    other
                        .steps_apart
                        .total_cmp(&one.steps_apart)
                        .then(one.width.cmp(&other.width))
                });
            }
            Err(err) => {
                all_answered = false;
                // One slow picture of the web looks like a Plex that is away: the next album tells which.
                if err.holds_for_every_request() {
                    break;
                }
            }
        }
    }
    Measured {
        best: best.map(|candidate| candidate.cover),
        all_answered,
    }
}

// `None` when `cover` is too narrow to take the place of what is shown, another
// picture, a dull copy, or not there.
async fn sharper<'cover>(
    plex: &PlexClient,
    entry: &AlbumEntry,
    cover: Cover<'cover>,
    shown: &Shown,
) -> Result<Option<Candidate<'cover>>, PlexError> {
    match measured(plex, cover, shown).await {
        Err(PlexError::NotFound { .. }) => Ok(None),
        Err(err) => {
            log_unanswered(entry, cover, &err);
            Err(err)
        }
        Ok(candidate) => Ok(candidate),
    }
}

async fn measured<'cover>(
    plex: &PlexClient,
    cover: Cover<'cover>,
    shown: &Shown,
) -> Result<Option<Candidate<'cover>>, PlexError> {
    let width = width_of(&plex.picture(cover.picture()).await?);
    let Some(width) = width.filter(|width| is_sharper(*width, shown)) else {
        return Ok(None);
    };
    let steps_apart = match shown {
        Shown::Nothing => Some(0.0),
        Shown::Small { copy, .. } => SmallCopy::read(&plex.small_picture(cover.picture()).await?)
            .filter(|offered| is_as_good(offered, copy))
            .map(|offered| (offered.colour_distance(copy) / NEARNESS_STEP).floor()),
    };
    Ok(steps_apart.map(|steps_apart| Candidate {
        cover,
        steps_apart,
        width,
    }))
}

// Whether `offered` shows the picture `shown` does, and not in duller colours.
fn is_as_good(offered: &SmallCopy, shown: &SmallCopy) -> bool {
    let apart = offered.colour_distance(shown);
    SAME_PICTURE <= offered.likeness(shown)
        && apart <= COLOURS_AT_MOST_APART
        && (apart <= COLOURS_ALIKE || STRENGTH_KEPT * shown.strength() <= offered.strength())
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

fn log_unanswered(entry: &AlbumEntry, cover: Cover<'_>, err: &PlexError) {
    tracing::debug!(
        entry = entry.key,
        cover = %redact::log_excerpt(&cover.origin()),
        error = %redact::log_excerpt(&err.to_string()),
        "Plex got no answer for a cover it could give an album",
    );
}
