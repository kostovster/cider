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
        file_name_len(&path) <= STAGED_NAME_MAX && path.extension().is_some_and(|ext| ext == "mkv"),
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
