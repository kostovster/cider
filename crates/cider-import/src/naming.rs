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

use crate::fs::{STAGING_SUFFIX_MAX_BYTES, sanitise_component};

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
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::path::Path;

    use cider_core::QualityTier;

    use crate::fs::STAGING_SUFFIX_MAX_BYTES;

    use super::{destination_path, scheme_tier};

    // The longest file name a library file can take while its staging suffix
    // still fits in one path component.
    const STAGED_NAME_MAX: usize = 255 - STAGING_SUFFIX_MAX_BYTES;

    #[test]
    fn the_scheme_tier_is_the_whole_tag_after_the_last_space() {
        for (stem, expected) in [
            ("Heat (1995) WEBDL-1080p", Some(QualityTier::WebDl1080p)),
            ("Heat (1995) 1080p", Some(QualityTier::UnknownSource1080p)),
            (
                "Lost - S01E02 - Pilot Bluray-720p",
                Some(QualityTier::BluRay720p),
            ),
            ("Heat (1995) SDTV", Some(QualityTier::Sdtv)),
            ("Heat.1995.WEBDL-1080p", None),
            ("Heat (1995)", None),
            ("Heat (1995) WEBDL-1080p extended", None),
        ] {
            assert_eq!(expected, scheme_tier(stem), "{stem}");
        }
    }

    #[test]
    fn a_long_movie_title_leaves_room_for_the_staging_suffix() {
        let title = "交響曲第九番ニ短調".repeat(8);
        let path = destination_path(
            Path::new("/movies"),
            &title,
            Some(1999),
            QualityTier::WebDl1080p,
            "mkv",
        );
        assert!(
            file_name_len(&path) <= STAGED_NAME_MAX
                && path.extension().is_some_and(|ext| ext == "mkv"),
            "a long title's file name leaves room for the staging suffix and keeps its \
             extension: {path:?}"
        );
        assert_eq!(
            Some(format!("{title} (1999)").as_str()),
            path.parent()
                .and_then(Path::file_name)
                .and_then(|dir| dir.to_str()),
            "the folder, which is never staged, keeps the whole title"
        );
    }

    #[test]
    fn matches_radarr_standard_format() {
        let path = destination_path(
            Path::new("/movies"),
            "Fight Club",
            Some(1999),
            QualityTier::BluRay1080p,
            "mkv",
        );
        assert_eq!(
            Path::new("/movies/Fight Club (1999)/Fight Club (1999) Bluray-1080p.mkv"),
            path,
        );
    }

    #[test]
    fn extension_with_leading_dot_is_normalised() {
        let path = destination_path(
            Path::new("/movies"),
            "Heat",
            Some(1995),
            QualityTier::WebDl2160p,
            ".mkv",
        );
        assert_eq!(
            Path::new("/movies/Heat (1995)/Heat (1995) WEBDL-2160p.mkv"),
            path,
        );
    }

    #[test]
    fn missing_year_drops_the_year_segment() {
        let path = destination_path(
            Path::new("/movies"),
            "Untitled",
            None,
            QualityTier::WebDl1080p,
            "mkv",
        );
        assert_eq!(Path::new("/movies/Untitled/Untitled WEBDL-1080p.mkv"), path,);
    }

    #[test]
    fn unknown_quality_drops_the_quality_segment() {
        let path = destination_path(
            Path::new("/movies"),
            "Mystery",
            Some(2020),
            QualityTier::Unknown,
            "mkv",
        );
        assert_eq!(Path::new("/movies/Mystery (2020)/Mystery (2020).mkv"), path);
    }

    #[test]
    fn reserved_chars_in_title_are_sanitised() {
        let path = destination_path(
            Path::new("/movies"),
            "Face/Off",
            Some(1997),
            QualityTier::BluRay1080p,
            "mkv",
        );
        assert_eq!(
            Path::new("/movies/Face-Off (1997)/Face-Off (1997) Bluray-1080p.mkv"),
            path,
        );
    }

    #[test]
    fn no_extension_yields_extensionless_name() {
        let path = destination_path(
            Path::new("/movies"),
            "Disc",
            Some(2001),
            QualityTier::BluRay1080p,
            "",
        );
        assert_eq!(
            Path::new("/movies/Disc (2001)/Disc (2001) Bluray-1080p"),
            path,
        );
    }

    fn file_name_len(path: &Path) -> usize {
        path.file_name().expect("a file name").len()
    }

    mod tv {
        use std::path::Path;

        use cider_core::QualityTier;

        use super::super::episode_destination_path;
        use super::{STAGED_NAME_MAX, file_name_len};

        #[test]
        fn a_long_episode_title_leaves_room_for_the_staging_suffix() {
            let title = "交響曲第九番ニ短調".repeat(8);
            let path = episode_destination_path(
                Path::new("/tv"),
                "Breaking Bad",
                3,
                &[7],
                Some(&title),
                QualityTier::WebDl1080p,
                "mkv",
            );
            assert!(
                file_name_len(&path) <= STAGED_NAME_MAX
                    && path.extension().is_some_and(|ext| ext == "mkv"),
                "a long title's file name leaves room for the staging suffix and keeps its \
                 extension: {path:?}"
            );
        }

        #[test]
        fn matches_sonarr_standard_single_episode() {
            let path = episode_destination_path(
                Path::new("/tv"),
                "Breaking Bad",
                3,
                &[7],
                Some("One Minute"),
                QualityTier::WebDl1080p,
                "mkv",
            );
            assert_eq!(
                Path::new(
                    "/tv/Breaking Bad/Season 03/Breaking Bad - S03E07 - One Minute WEBDL-1080p.mkv"
                ),
                path,
            );
        }

        #[test]
        fn multi_episode_file_uses_the_range_tag() {
            let path = episode_destination_path(
                Path::new("/tv"),
                "Breaking Bad",
                3,
                &[7, 8],
                None,
                QualityTier::BluRay1080p,
                "mkv",
            );
            assert_eq!(
                Path::new("/tv/Breaking Bad/Season 03/Breaking Bad - S03E07-E08 Bluray-1080p.mkv"),
                path,
            );
        }

        #[test]
        fn season_zero_lands_under_specials() {
            let path = episode_destination_path(
                Path::new("/tv"),
                "Doctor Who",
                0,
                &[1],
                Some("The Christmas Invasion"),
                QualityTier::WebDl720p,
                "mkv",
            );
            assert_eq!(
                Path::new(
                    "/tv/Doctor Who/Specials/Doctor Who - S00E01 - The Christmas Invasion WEBDL-720p.mkv"
                ),
                path,
            );
        }

        #[test]
        fn missing_episode_title_drops_that_segment() {
            let path = episode_destination_path(
                Path::new("/tv"),
                "The Wire",
                1,
                &[1],
                None,
                QualityTier::WebDl1080p,
                "mkv",
            );
            assert_eq!(
                Path::new("/tv/The Wire/Season 01/The Wire - S01E01 WEBDL-1080p.mkv"),
                path,
            );
        }

        #[test]
        fn unknown_quality_drops_the_quality_segment() {
            let path = episode_destination_path(
                Path::new("/tv"),
                "Mystery",
                2,
                &[3],
                Some("Clue"),
                QualityTier::Unknown,
                "mkv",
            );
            assert_eq!(
                Path::new("/tv/Mystery/Season 02/Mystery - S02E03 - Clue.mkv"),
                path,
            );
        }

        #[test]
        fn reserved_chars_in_titles_are_sanitised() {
            let path = episode_destination_path(
                Path::new("/tv"),
                "Face/Off",
                1,
                &[1],
                Some("A/B"),
                QualityTier::WebDl1080p,
                "mkv",
            );
            assert_eq!(
                Path::new("/tv/Face-Off/Season 01/Face-Off - S01E01 - A-B WEBDL-1080p.mkv"),
                path,
            );
        }

        #[test]
        fn extension_with_leading_dot_is_normalised() {
            let path = episode_destination_path(
                Path::new("/tv"),
                "Show",
                10,
                &[12],
                None,
                QualityTier::WebDl2160p,
                ".mkv",
            );
            assert_eq!(
                Path::new("/tv/Show/Season 10/Show - S10E12 WEBDL-2160p.mkv"),
                path,
            );
        }
    }

    mod music {
        use std::path::{Path, PathBuf};

        use cider_core::{Album, MbId, ReleaseType};
        use jiff::Timestamp;

        use super::super::{
            FolderMark, TrackNameRequest, album_destination_dir, album_folder, track_file_name,
        };
        use super::{STAGED_NAME_MAX, file_name_len};

        // 2003-01-01T00:00:00Z.
        const IN_2003: i64 = 1_041_379_200;

        fn album(id: i64, title: &str, release_type: ReleaseType, mb_id: Option<&str>) -> Album {
            Album {
                id,
                artist_id: 1,
                mb_id: mb_id.map(|id| MbId::try_from(id).expect("mbid")),
                title: title.to_owned(),
                release_type,
                released_at: Some(Timestamp::from_second(IN_2003).expect("2003")),
                monitored: true,
                cover_art_url: None,
            }
        }

        fn folders(albums: &[Album]) -> Vec<String> {
            albums
                .iter()
                .map(|each| {
                    album_folder(
                        &each.title,
                        Some(2003),
                        FolderMark::of(each, albums).as_ref(),
                    )
                })
                .collect()
        }

        #[derive(Clone, Copy)]
        struct Scheme<'text> {
            artist: &'text str,
            album: &'text str,
            year: Option<i32>,
            name: TrackNameRequest<'text>,
        }

        fn scheme<'text>(
            artist: &'text str,
            album: &'text str,
            disc: u16,
            track: u16,
            multi_disc: bool,
            title: &'text str,
        ) -> Scheme<'text> {
            Scheme {
                artist,
                album,
                year: Some(1997),
                name: TrackNameRequest {
                    disc,
                    track,
                    multi_disc,
                    compilation: false,
                    track_artist: None,
                    title,
                    extension: "flac",
                },
            }
        }

        fn scheme_file(scheme: &Scheme<'_>) -> PathBuf {
            album_destination_dir(
                Path::new("/music"),
                scheme.artist,
                scheme.album,
                scheme.year,
                scheme.name.compilation,
                None,
            )
            .join(track_file_name(&scheme.name))
        }

        #[test]
        fn an_album_no_other_shares_a_folder_name_with_keeps_title_and_year() {
            let albums = [
                album(1, "Feel It Out", ReleaseType::Album, None),
                album(2, "Beautiful", ReleaseType::Single, None),
                album(3, "Feel it Out", ReleaseType::Single, None),
            ];

            assert_eq!(
                vec![
                    "Feel It Out (2003)",
                    "Beautiful (2003)",
                    "Feel it Out (2003)"
                ],
                folders(&albums),
                "another title, and a title differing only in case, share no folder name",
            );
        }

        #[test]
        fn albums_of_one_name_and_two_types_add_their_type() {
            let albums = [
                album(10_745, "Feel It Out", ReleaseType::Album, None),
                album(10_741, "Feel It Out", ReleaseType::Single, None),
            ];

            assert_eq!(
                vec!["Feel It Out (2003) [Album]", "Feel It Out (2003) [Single]"],
                folders(&albums),
            );
        }

        #[test]
        fn albums_of_one_name_and_one_type_add_their_release_group() {
            let albums = [
                album(
                    1,
                    "Study Guide",
                    ReleaseType::Album,
                    Some("e31ed653-672c-4432-91e8-4565a6202fc8"),
                ),
                album(
                    2,
                    "Study Guide",
                    ReleaseType::Single,
                    Some("262955df-6d4f-4b6b-9945-d244fc48c075"),
                ),
                album(
                    3,
                    "Study Guide",
                    ReleaseType::Single,
                    Some("f588f744-f9b9-4312-bbd6-d681d520a919"),
                ),
            ];

            assert_eq!(
                vec![
                    "Study Guide (2003) [Album]",
                    "Study Guide (2003) [Single 262955df]",
                    "Study Guide (2003) [Single f588f744]",
                ],
                folders(&albums),
            );
        }

        #[test]
        fn an_ep_reads_ep() {
            let albums = [
                album(1, "He Not In", ReleaseType::Ep, None),
                album(2, "He Not In", ReleaseType::Other, None),
            ];

            assert_eq!(
                vec!["He Not In (2003) [EP]", "He Not In (2003) [Other]"],
                folders(&albums),
            );
        }

        #[test]
        fn an_album_of_a_shared_type_with_no_release_group_adds_its_type_alone() {
            let albums = [
                album(1, "Pressure", ReleaseType::Single, None),
                album(
                    2,
                    "Pressure",
                    ReleaseType::Single,
                    Some("f588f744-f9b9-4312-bbd6-d681d520a919"),
                ),
            ];

            assert_eq!(
                vec![
                    "Pressure (2003) [Single]",
                    "Pressure (2003) [Single f588f744]"
                ],
                folders(&albums),
            );
        }

        #[test]
        fn a_marked_folder_with_no_year_adds_the_mark_to_the_title() {
            let mut albums = [
                album(1, "Honey", ReleaseType::Album, None),
                album(2, "Honey", ReleaseType::Single, None),
            ];
            for each in &mut albums {
                each.released_at = None;
            }

            assert_eq!(
                Some("Honey [Single]".to_owned()),
                FolderMark::of(&albums[1], &albums).map(|mark| album_folder(
                    "Honey",
                    None,
                    Some(&mark)
                )),
            );
        }

        #[test]
        fn a_long_marked_folder_fits_one_component_and_keeps_apart_from_the_unmarked() {
            let title = "x".repeat(250);
            let albums = [
                album(1, &title, ReleaseType::Album, None),
                album(2, &title, ReleaseType::Single, None),
            ];
            let mark = FolderMark::of(&albums[1], &albums).expect("a mark");

            let marked = album_folder(&title, Some(2003), Some(&mark));

            assert!(marked.len() <= 255, "{} bytes", marked.len());
            assert_ne!(album_folder(&title, Some(2003), None), marked);
        }

        #[test]
        fn a_long_dated_marked_folder_is_cut_and_hashed_once() {
            let title = "x".repeat(250);
            let albums = [
                album(1, &title, ReleaseType::Album, None),
                album(2, &title, ReleaseType::Single, None),
            ];
            let mark = FolderMark::of(&albums[1], &albums).expect("a mark");

            assert_eq!(
                format!("{}-c5642b8b", "x".repeat(246)),
                album_folder(&title, Some(2003), Some(&mark)),
            );
        }

        #[test]
        fn a_long_track_title_leaves_room_for_the_staging_suffix() {
            let title = "交響曲第九番ニ短調".repeat(8);
            let path = scheme_file(&scheme("Flume", "Hi This Is Flume", 1, 1, false, &title));
            assert!(
                file_name_len(&path) <= STAGED_NAME_MAX
                    && path.extension().is_some_and(|ext| ext == "flac"),
                "a long title's file name leaves room for the staging suffix and keeps its \
                 extension: {path:?}"
            );
        }

        #[test]
        fn single_disc_drops_the_disc_segment() {
            let path = scheme_file(&scheme(
                "Radiohead",
                "OK Computer",
                1,
                6,
                false,
                "Karma Police",
            ));
            assert_eq!(
                Path::new("/music/Radiohead/OK Computer (1997)/06 - Karma Police.flac"),
                path,
            );
        }

        #[test]
        fn multi_disc_keeps_the_disc_segment() {
            let path = scheme_file(&scheme(
                "The Beatles",
                "The Beatles",
                2,
                3,
                true,
                "Glass Onion",
            ));
            assert_eq!(
                Path::new("/music/The Beatles/The Beatles (1997)/02-03 - Glass Onion.flac"),
                path,
            );
        }

        #[test]
        fn compilation_lands_under_compilations_with_per_track_artist() {
            let base = scheme("Various Artists", "Now 2020", 1, 4, false, "A Hit");
            let path = scheme_file(&Scheme {
                name: TrackNameRequest {
                    compilation: true,
                    track_artist: Some("Some Band"),
                    ..base.name
                },
                ..base
            });
            assert_eq!(
                Path::new("/music/Compilations/Now 2020 (1997)/04 - Some Band - A Hit.flac"),
                path,
                "a compilation files under Compilations/ with the per-track artist in the name",
            );
        }

        #[test]
        fn non_compilation_never_uses_per_track_artist_even_when_present() {
            // A single-artist album where a per-track artist happens to be set
            // must NOT put it in the name nor change the folder.
            let base = scheme("Radiohead", "OK Computer", 1, 6, false, "Karma Police");
            let path = scheme_file(&Scheme {
                name: TrackNameRequest {
                    compilation: false,
                    track_artist: Some("Featured Guest"),
                    ..base.name
                },
                ..base
            });
            assert_eq!(
                Path::new("/music/Radiohead/OK Computer (1997)/06 - Karma Police.flac"),
                path,
                "a non-compilation ignores any per-track artist in both folder and name",
            );
        }

        #[test]
        fn missing_year_drops_the_year_segment() {
            let path = scheme_file(&Scheme {
                year: None,
                ..scheme("Artist", "Untitled", 1, 1, false, "Track One")
            });
            assert_eq!(
                Path::new("/music/Artist/Untitled/01 - Track One.flac"),
                path,
            );
        }

        #[test]
        fn reserved_chars_in_components_are_sanitised() {
            let path = scheme_file(&scheme("AC/DC", "Back/Slash", 1, 1, false, "T/N/T"));
            assert_eq!(
                Path::new("/music/AC-DC/Back-Slash (1997)/01 - T-N-T.flac"),
                path,
            );
        }

        #[test]
        fn extension_with_leading_dot_is_normalised() {
            let base = scheme("Artist", "Album", 1, 2, false, "Song");
            let path = scheme_file(&Scheme {
                name: TrackNameRequest {
                    extension: ".mp3",
                    ..base.name
                },
                ..base
            });
            assert_eq!(Path::new("/music/Artist/Album (1997)/02 - Song.mp3"), path,);
        }

        #[test]
        fn track_numbers_zero_pad_to_two_digits() {
            let path = scheme_file(&scheme("Artist", "Album", 1, 12, false, "Twelve"));
            assert!(
                path.to_string_lossy().contains("/12 - Twelve.flac"),
                "double-digit track numbers are not over-padded: {}",
                path.display(),
            );
        }
    }
}
