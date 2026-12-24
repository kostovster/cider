//! Library path naming — the fixed template that maps a movie + resolved
//! quality + file extension onto the destination path under a root folder.
//!
//! The template is a `const` so the layout is one place and never drifts:
//! `{Title} ({Year})/{Title} ({Year}) {Quality Full}.<ext>`,
//! mirroring Radarr's standard movie format. Every component is run through
//! [`crate::fs::sanitise_component`] so a title with a slash, a reserved char,
//! or trailing whitespace produces a safe path.
//!
//! A movie with no known year drops the ` (Year)` segment rather than emitting an
//! empty `()` — Radarr does the same. An unclassified quality
//! ([`QualityTier::Unknown`]) drops the ` {Quality}` segment so the file is still
//! named, just without a tier tag.

use std::fmt;
use std::path::{Path, PathBuf};

use cider_common::path::sanitise_component_reserving;
use cider_core::{Album, QualityTier, ReleaseType};
use jiff::Timestamp;
use jiff::tz::TimeZone;

use crate::fs::sanitise_component;
use crate::fs::temp_name::STAGING_SUFFIX_MAX_BYTES;

const EXTENSION_SEPARATOR: &str = ".";
const QUALITY_SEPARATOR: char = ' ';

// The strings are the naming contract; they are not the storage-layer enum strings and are free to read like Radarr.
const fn quality_full(tier: QualityTier) -> Option<&'static str> {
    match tier {
        QualityTier::Sdtv => Some("SDTV"),
        QualityTier::WebDl480p => Some("WEBDL-480p"),
        QualityTier::BluRay480p => Some("Bluray-480p"),
        // Resolution-only rungs carry a bare-resolution tag — naming
        // the resolution alone is honest, where a `WEBDL-`/`Bluray-` prefix
        // would fabricate the very source the tier records as unknown.
        QualityTier::UnknownSource720p => Some("720p"),
        QualityTier::WebDl720p => Some("WEBDL-720p"),
        QualityTier::BluRay720p => Some("Bluray-720p"),
        QualityTier::UnknownSource1080p => Some("1080p"),
        QualityTier::WebDl1080p => Some("WEBDL-1080p"),
        QualityTier::BluRay1080p => Some("Bluray-1080p"),
        QualityTier::UnknownSource2160p => Some("2160p"),
        QualityTier::WebDl2160p => Some("WEBDL-2160p"),
        QualityTier::BluRay2160p => Some("Bluray-2160p"),
        // `Unknown` and the audio tiers carry no video naming tag: the movie /
        // TV import path never resolves to an audio tier, and the music naming
        // surface lands with its own pipeline. The name drops the tag.
        QualityTier::Unknown
        | QualityTier::Flac
        | QualityTier::Mp3_320
        | QualityTier::Mp3_V0
        | QualityTier::Vorbis_High
        | QualityTier::Aac_256
        | QualityTier::AudioOther => None,
    }
}

/// The video tier whose naming tag ends `stem` after a space, as this scheme
/// writes it; `None` when `stem` ends in no tag.
pub(crate) fn scheme_tier(stem: &str) -> Option<QualityTier> {
    QualityTier::video_ladder().iter().copied().find(|tier| {
        quality_full(*tier).is_some_and(|tag| {
            stem.strip_suffix(tag)
                .is_some_and(|head| head.ends_with(QUALITY_SEPARATOR))
        })
    })
}

fn dated<Year>(title: &str, year: Option<Year>) -> String
where
    Year: fmt::Display,
{
    let title = sanitise_component(title);
    match year {
        None => title,
        // The combined name is re-sanitised so a title ending in whitespace
        // plus the ` (Year)` suffix can never reintroduce a reserved sequence.
        Some(year) => sanitise_component(&format!("{title} ({year})")),
    }
}

fn file_name(title: &str, year: Option<u16>, quality: QualityTier, extension: &str) -> String {
    let stem = dated(title, year);
    let base = quality_full(quality)
        .map_or_else(|| stem.clone(), |q| format!("{stem}{QUALITY_SEPARATOR}{q}"));
    file_component(&base, extension)
}

// The dot is a structural separator, so the base and the extension are
// sanitised apart.
fn file_component(base: &str, extension: &str) -> String {
    let raw_ext = extension.trim_start_matches('.').trim();
    if raw_ext.is_empty() {
        return sanitise_component_reserving(base, STAGING_SUFFIX_MAX_BYTES);
    }
    let ext = sanitise_component(raw_ext);
    let base = sanitise_component_reserving(
        base,
        STAGING_SUFFIX_MAX_BYTES + EXTENSION_SEPARATOR.len() + ext.len(),
    );
    format!("{base}{EXTENSION_SEPARATOR}{ext}")
}

/// Build the absolute destination path for an imported movie file under
/// `root_folder` using the fixed template.
///
/// `extension` is the source file's extension (with or without a leading dot,
/// e.g. `mkv` or `.mkv`). The returned path is
/// `root_folder/Title (Year)/Title (Year) Quality.ext`, every component
/// sanitised. The caller checks the total length against the filesystem limit
/// via [`crate::fs::path_within_limit`] before staging.
#[must_use]
pub fn destination_path(
    root_folder: &Path,
    title: &str,
    year: Option<u16>,
    quality: QualityTier,
    extension: &str,
) -> PathBuf {
    let dir_component = dated(title, year);
    let name = file_name(title, year, quality, extension);
    root_folder.join(dir_component).join(name)
}

const SPECIALS_FOLDER: &str = "Specials";

fn season_folder(season: u16) -> String {
    if season == 0 {
        return SPECIALS_FOLDER.to_owned();
    }
    format!("Season {season:02}")
}

// Series title, episode title, and quality are joined into one string and sanitised together so a title ending in whitespace cannot reintroduce a reserved sequence across the structural separators.
fn episode_file_base(
    series_title: &str,
    season: u16,
    episodes: &[u16],
    episode_title: Option<&str>,
    quality: QualityTier,
) -> String {
    use std::fmt::Write as _;

    let tag = cider_core::format_season_episode_tag(season, episodes);
    let mut base = format!("{series_title} - {tag}");
    if let Some(title) = episode_title
        .map(str::trim)
        .filter(|title| !title.is_empty())
    {
        // Infallible: writing to a `String` never errors (the `Write` impl for
        // `String` is total); the `let _` discards the always-`Ok` result.
        let _ = write!(base, " - {title}");
    }
    if let Some(quality) = quality_full(quality) {
        let _ = write!(base, "{QUALITY_SEPARATOR}{quality}");
    }
    base
}

/// Build the absolute destination path for an imported episode file.
///
/// The fixed Sonarr-standard template under `root_folder` is
/// `{Series Title}/Season {NN}/{Series Title} - S{NN}E{MM} - {Episode Title} {Quality Full}.<ext>`.
///
/// A season-0 file lands under `{Series Title}/Specials/` instead of a numbered
/// season folder. A multi-episode file uses the `S{NN}E{MM}-E{MM}` tag (one
/// `-E{MM}` per extra episode). `extension` accepts a leading dot or not. The
/// episode-title and quality segments drop when unknown. Every component is run
/// through [`crate::fs::sanitise_component`]; the caller checks the total length
/// against the filesystem limit via [`crate::fs::path_within_limit`] before
/// staging.
#[must_use]
pub fn episode_destination_path(
    root_folder: &Path,
    series_title: &str,
    season: u16,
    episodes: &[u16],
    episode_title: Option<&str>,
    quality: QualityTier,
    extension: &str,
) -> PathBuf {
    let series_component = sanitise_component(series_title);
    let season_component = sanitise_component(&season_folder(season));
    let base = episode_file_base(series_title, season, episodes, episode_title, quality);
    let name = file_component(&base, extension);
    root_folder
        .join(series_component)
        .join(season_component)
        .join(name)
}

const COMPILATIONS_FOLDER: &str = "Compilations";

const MARK_RELEASE_GROUP_CHARS: usize = 8;

pub(crate) fn year_of(released_at: Timestamp) -> i32 {
    i32::from(released_at.to_zoned(TimeZone::UTC).year())
}

/// What an album's folder adds after its year to stand apart from its artist's
/// other albums of the same folder name.
///
/// Its release type, and, when one of those has its type too, the first 8
/// characters of its release group id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderMark {
    release_type: ReleaseType,
    release_group: ReleaseGroupMark,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ReleaseGroupMark {
    Unneeded,
    Named(String),
    Missing,
}

impl FolderMark {
    /// The mark of `album` among `artist_albums`, every album of its artist;
    /// `None` when none of the others has a folder of its name.
    #[must_use]
    pub fn of(album: &Album, artist_albums: &[Album]) -> Option<Self> {
        let name = album_folder_of(album, None);
        let sharing: Vec<&Album> = artist_albums
            .iter()
            .filter(|other| other.id != album.id && album_folder_of(other, None) == name)
            .collect();
        if sharing.is_empty() {
            return None;
        }
        let same_type = sharing
            .iter()
            .any(|other| other.release_type == album.release_type);
        let release_group = match (same_type, &album.mb_id) {
            (false, _) => ReleaseGroupMark::Unneeded,
            (true, Some(id)) => ReleaseGroupMark::Named(
                id.as_str().chars().take(MARK_RELEASE_GROUP_CHARS).collect(),
            ),
            (true, None) => ReleaseGroupMark::Missing,
        };
        Some(Self {
            release_type: album.release_type,
            release_group,
        })
    }

    #[must_use]
    pub(crate) const fn lacks_its_release_group(&self) -> bool {
        matches!(self.release_group, ReleaseGroupMark::Missing)
    }
}

impl fmt::Display for FolderMark {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match self.release_type {
            ReleaseType::Ep => "EP",
            other => other.as_str(),
        };
        match &self.release_group {
            ReleaseGroupMark::Named(prefix) => write!(f, "{kind} {prefix}"),
            ReleaseGroupMark::Unneeded | ReleaseGroupMark::Missing => f.write_str(kind),
        }
    }
}

// `Album Title (Year)`, as Lidarr names album folders, or bare `Album Title`
// when the year is unknown, then ` [Mark]` when it has one; sanitised as one
// component.
fn album_folder(album_title: &str, year: Option<i32>, mark: Option<&FolderMark>) -> String {
    mark.map_or_else(
        || dated(album_title, year),
        // Built from the dated text before its sanitising, then sanitised
        // whole once, so a title too long for one component is cut and hashed
        // once.
        |mark| {
            let title = sanitise_component(album_title);
            let dated = match year {
                None => title,
                Some(year) => format!("{title} ({year})"),
            };
            sanitise_component(&format!("{dated} [{mark}]"))
        },
    )
}

pub(crate) fn album_folder_of(album: &Album, mark: Option<&FolderMark>) -> String {
    album_folder(&album.title, album.released_at.map(year_of), mark)
}

// Disc, track, artist, and title are joined and sanitised together so a title ending in whitespace cannot reintroduce a reserved sequence across the separators.
fn track_file_base(
    disc: u16,
    track: u16,
    multi_disc: bool,
    artist: Option<&str>,
    title: &str,
) -> String {
    let number = if multi_disc {
        format!("{disc:02}-{track:02}")
    } else {
        format!("{track:02}")
    };
    let mut base = format!("{number} - ");
    if let Some(artist) = artist.map(str::trim).filter(|a| !a.is_empty()) {
        base.push_str(artist);
        base.push_str(" - ");
    }
    base.push_str(title);
    base
}

pub(crate) fn track_file_name(request: &TrackNameRequest<'_>) -> String {
    // The per-track artist is only put in the name for a compilation — a
    // single-artist album never repeats its artist in every file name.
    let file_artist = request
        .compilation
        .then_some(request.track_artist)
        .flatten();
    let base = track_file_base(
        request.disc,
        request.track,
        request.multi_disc,
        file_artist,
        request.title,
    );
    file_component(&base, request.extension)
}

/// The album's scheme folder: `{root}/{Artist|Compilations}/{Album (Year)}`,
/// followed by ` [{mark}]` when `mark` is given.
#[must_use]
pub fn album_destination_dir(
    root_folder: &Path,
    artist_name: &str,
    album_title: &str,
    year: Option<i32>,
    compilation: bool,
    mark: Option<&FolderMark>,
) -> PathBuf {
    let top = if compilation {
        sanitise_component(COMPILATIONS_FOLDER)
    } else {
        sanitise_component(artist_name)
    };
    root_folder
        .join(top)
        .join(album_folder(album_title, year, mark))
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct TrackNameRequest<'name> {
    pub disc: u16,
    pub track: u16,
    pub multi_disc: bool,
    pub compilation: bool,
    pub track_artist: Option<&'name str>,
    pub title: &'name str,
    // With or without a leading dot.
    pub extension: &'name str,
}

#[cfg(test)]
mod test;
