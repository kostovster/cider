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
            .filter(|entry| {
                audio_name(entry).is_some_and(|name| super::name::names_the_track(&title, name))
            })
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
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use cider_download::WantedFiles;

    use super::ExpectedAlbum;
    use crate::torrent_meta::{parse_torrent_meta, torrent_bytes as torrent};

    #[test]
    fn a_track_file_whose_metainfo_path_climbs_out_of_the_torrent_is_never_selected() {
        let meta = parse_torrent_meta(&torrent(
            "Compilation",
            &[
                (&["..", "02 - Track 2.flac"], 10),
                (&["a/b", "02 - Track 2.flac"], 10),
            ],
        ))
        .expect("a torrent with hostile path components still decodes");
        let plain = parse_torrent_meta(&torrent(
            "Compilation",
            &[(&["CD1", "02 - Track 2.flac"], 10)],
        ))
        .expect("a torrent with plain path components decodes");

        assert_eq!(
            (None, Some("CD1/02 - Track 2.flac".to_owned())),
            (meta.track_file("Track 2"), plain.track_file("Track 2")),
            "a path component naming `..` or holding a separator selects nothing",
        );
    }

    #[test]
    fn a_track_file_whose_name_holds_the_title_inside_another_selects_nothing() {
        let crate_of = |files: &[&str]| {
            let entries: Vec<(&[&str], u64)> = files
                .iter()
                .map(|file| (std::slice::from_ref(file), 10))
                .collect();
            parse_torrent_meta(&torrent("Crate", &entries)).expect("a crate of files decodes")
        };

        assert_eq!(
            (None, Some("02 - Pressure.flac".to_owned())),
            (
                crate_of(&["091-adam_curtain-no_pressure_(original_mix).flac"])
                    .track_file("Pressure"),
                crate_of(&[
                    "091-adam_curtain-no_pressure_(original_mix).flac",
                    "02 - Pressure.flac"
                ])
                .track_file("Pressure"),
            ),
            "`No Pressure` is another song; the file named `Pressure` is the track's",
        );
    }

    fn expected(titles: &[&str]) -> ExpectedAlbum {
        ExpectedAlbum {
            track_titles: titles.iter().map(|t| (*t).to_owned()).collect(),
        }
    }

    #[test]
    fn selects_the_wanted_album_folder_from_a_discography_pack() {
        // Two album folders under one pack root; the wanted album is "Album B".
        let bytes = torrent(
            "Brock Berrigan Discography",
            &[
                (&["Album A", "01 - Alpha.flac"], 10),
                (&["Album A", "02 - Beta.flac"], 10),
                (&["Album B", "01 - Sunrise.flac"], 10),
                (&["Album B", "02 - Moonlit Drive.flac"], 10),
                (&["Album B", "cover.jpg"], 5),
            ],
        );
        let meta = parse_torrent_meta(&bytes).unwrap();
        // Every file in the matched folder, including the non-audio sidecar.
        assert_eq!(
            WantedFiles::new(vec![
                "Album B/01 - Sunrise.flac".to_owned(),
                "Album B/02 - Moonlit Drive.flac".to_owned(),
                "Album B/cover.jpg".to_owned(),
            ]),
            meta.album_files(&expected(&["Sunrise", "Moonlit Drive"])),
        );
    }

    #[test]
    fn rejects_a_pack_that_does_not_contain_the_wanted_album() {
        let bytes = torrent(
            "Pack",
            &[
                (&["Album A", "01 - Alpha.flac"], 10),
                (&["Album A", "02 - Beta.flac"], 10),
            ],
        );
        let meta = parse_torrent_meta(&bytes).unwrap();
        assert!(
            meta.album_files(&expected(&["Sunrise", "Moonlit Drive"]))
                .is_none()
        );
    }

    #[test]
    fn rejects_a_pack_whose_album_folder_is_another_version() {
        let bytes = torrent(
            "Brock Berrigan Discography",
            &[
                (&["Album A", "01 - Alpha.flac"], 10),
                (&["Album A", "02 - Beta.flac"], 10),
                (&["Album B (Live)", "01 - Sunrise (Live).flac"], 10),
                (&["Album B (Live)", "02 - Moonlit Drive (Live).flac"], 10),
            ],
        );
        let meta = parse_torrent_meta(&bytes).unwrap();
        assert!(
            meta.album_files(&expected(&["Sunrise", "Moonlit Drive"]))
                .is_none(),
            "a folder of (Live) files is another version of the plain album",
        );
    }

    #[test]
    fn a_pack_folder_with_an_extra_track_downloads_only_the_albums_files() {
        let bytes = torrent(
            "Brock Berrigan Discography",
            &[
                (&["Album A", "01 - Alpha.flac"], 10),
                (&["Album A", "02 - Beta.flac"], 10),
                (&["Album B", "01 - Sunrise.flac"], 10),
                (&["Album B", "02 - Moonlit Drive.flac"], 10),
                (&["Album B", "03 - Bonus Beat.flac"], 10),
                (&["Album B", "cover.jpg"], 5),
            ],
        );
        let meta = parse_torrent_meta(&bytes).unwrap();

        assert_eq!(
            WantedFiles::new(vec![
                "Album B/01 - Sunrise.flac".to_owned(),
                "Album B/02 - Moonlit Drive.flac".to_owned(),
                "Album B/cover.jpg".to_owned(),
            ]),
            meta.album_files(&expected(&["Sunrise", "Moonlit Drive"])),
            "every title takes a file of its own, so the folder is the album and its extra \
             track is left undownloaded",
        );
    }

    #[test]
    fn an_extra_file_naming_another_version_does_not_refuse_the_folder() {
        let bytes = torrent(
            "Pack",
            &[
                (&["Album", "01 - Sunrise.flac"], 10),
                (&["Album", "02 - Moonlit Drive.flac"], 10),
                (&["Album", "03 - Sunrise (Live).flac"], 10),
                (&["Other Album", "01 - Alpha.flac"], 10),
            ],
        );
        let meta = parse_torrent_meta(&bytes).unwrap();
        assert_eq!(
            WantedFiles::new(vec![
                "Album/01 - Sunrise.flac".to_owned(),
                "Album/02 - Moonlit Drive.flac".to_owned(),
            ]),
            meta.album_files(&expected(&["Sunrise", "Moonlit Drive"])),
            "the (Live) file takes no title and is left undownloaded; the album's own files \
             are the album",
        );
    }

    #[test]
    fn a_folder_where_a_title_takes_no_file_of_its_own_is_passed_over() {
        let bytes = torrent(
            "Pack",
            &[
                (&["Album A", "01 - Sunrise.flac"], 10),
                (&["Album A", "02 - Alpha.flac"], 10),
                (&["Album A", "03 - Beta.flac"], 10),
                (&["Album B", "01 - Sunrise.flac"], 10),
                (&["Album B", "02 - Moonlit Drive.flac"], 10),
                (&["Album B", "03 - Bonus Beat.flac"], 10),
            ],
        );
        let meta = parse_torrent_meta(&bytes).unwrap();
        assert_eq!(
            WantedFiles::new(vec![
                "Album B/01 - Sunrise.flac".to_owned(),
                "Album B/02 - Moonlit Drive.flac".to_owned(),
            ]),
            meta.album_files(&expected(&["Sunrise", "Moonlit Drive"])),
            "Album A holds no file for Moonlit Drive, however many files it holds",
        );
    }

    #[test]
    fn an_extra_track_never_takes_a_title_from_the_albums_own_file() {
        let bytes = torrent(
            "Pack",
            &[
                (&["Album", "Away From Home.flac"], 10),
                (&["Album", "Home.flac"], 10),
                (&["Album", "Sunrise.flac"], 10),
                (&["Other Album", "01 - Alpha.flac"], 10),
            ],
        );
        let meta = parse_torrent_meta(&bytes).unwrap();
        assert_eq!(
            WantedFiles::new(vec![
                "Album/Home.flac".to_owned(),
                "Album/Sunrise.flac".to_owned()
            ]),
            meta.album_files(&expected(&["Home", "Sunrise"])),
            "the album's own Home.flac must be downloaded, not the extra track",
        );
    }

    #[test]
    fn an_extra_whose_name_holds_a_title_never_displaces_the_albums_own_file() {
        let bytes = torrent(
            "Artist - Discography",
            &[
                (&["Album", "01 - Love.flac"], 10),
                (&["Album", "02 - Home.flac"], 10),
                (&["Album", "03 - Lost Love.flac"], 10),
                (&["Other Album", "01 - Alpha.flac"], 10),
            ],
        );
        let meta = parse_torrent_meta(&bytes).unwrap();
        assert_eq!(
            WantedFiles::new(vec![
                "Album/01 - Love.flac".to_owned(),
                "Album/02 - Home.flac".to_owned()
            ]),
            meta.album_files(&expected(&["Love", "Home"])),
            "the album's own Love file must be downloaded and the Lost Love extra left out",
        );
    }

    #[test]
    fn a_pack_leaves_the_other_albums_audio_out() {
        let bytes = torrent(
            "Artist - Discography",
            &[
                (&["Album", "01 - Sunrise.flac"], 10),
                (&["Album", "02 - Moonlit Drive.flac"], 10),
                (&["Album", "cover.jpg"], 1),
                (&["Other Album", "01 - Alpha.flac"], 10),
                (&["Scans", "front.jpg"], 10),
            ],
        );
        let meta = parse_torrent_meta(&bytes).unwrap();
        assert_eq!(
            WantedFiles::new(vec![
                "Album/01 - Sunrise.flac".to_owned(),
                "Album/02 - Moonlit Drive.flac".to_owned(),
                "Album/cover.jpg".to_owned(),
            ]),
            meta.album_files(&expected(&["Sunrise", "Moonlit Drive"])),
        );
    }

    #[test]
    fn a_box_set_of_disc_numbered_albums_restricts_the_grab_to_the_wanted_album() {
        let bytes = torrent(
            "Artist - The Studio Albums (2CD Box)",
            &[
                (&["CD1 - First Album", "01 - Sunrise.flac"], 10),
                (&["CD1 - First Album", "02 - Moonlit Drive.flac"], 10),
                (&["CD2 - Second Album", "01 - Alpha.flac"], 10),
                (&["CD2 - Second Album", "02 - Beta.flac"], 10),
            ],
        );
        let meta = parse_torrent_meta(&bytes).unwrap();
        assert_eq!(
            WantedFiles::new(vec![
                "CD1 - First Album/01 - Sunrise.flac".to_owned(),
                "CD1 - First Album/02 - Moonlit Drive.flac".to_owned(),
            ]),
            meta.album_files(&expected(&["Sunrise", "Moonlit Drive"])),
        );
    }

    #[test]
    fn a_pack_whose_other_album_is_in_an_unimportable_format_is_restricted_to_the_album() {
        for ext in ["ape", "wv", "aiff", "dsf", "dff"] {
            let one = format!("01 - Alpha.{ext}");
            let two = format!("02 - Beta.{ext}");
            let bytes = torrent(
                "Artist - Discography",
                &[
                    (&["Album", "01 - Sunrise.flac"], 10),
                    (&["Album", "02 - Moonlit Drive.flac"], 10),
                    (&["Other Album", one.as_str()], 10_000),
                    (&["Other Album", two.as_str()], 10_000),
                ],
            );
            let meta = parse_torrent_meta(&bytes).unwrap();
            assert_eq!(
                WantedFiles::new(vec![
                    "Album/01 - Sunrise.flac".to_owned(),
                    "Album/02 - Moonlit Drive.flac".to_owned(),
                ]),
                meta.album_files(&expected(&["Sunrise", "Moonlit Drive"])),
                "{ext}",
            );
        }
    }

    #[test]
    fn a_flat_discography_restricts_the_grab_to_the_albums_files() {
        let bytes = torrent(
            "Artist - Discography",
            &[
                (&["Album A - 01 - Alpha.flac"], 10),
                (&["Album A - 02 - Beta.flac"], 10),
                (&["Album B - 01 - Sunrise.flac"], 10),
                (&["Album B - 02 - Moonlit Drive.flac"], 10),
                (&["folder.jpg"], 1),
            ],
        );
        let meta = parse_torrent_meta(&bytes).unwrap();
        assert_eq!(
            WantedFiles::new(vec![
                "Album B - 01 - Sunrise.flac".to_owned(),
                "Album B - 02 - Moonlit Drive.flac".to_owned(),
                "folder.jpg".to_owned(),
            ]),
            meta.album_files(&expected(&["Sunrise", "Moonlit Drive"])),
        );
    }

    #[test]
    fn empty_expected_tracklist_never_matches() {
        let bytes = torrent("Pack", &[(&["Album", "01 - X.flac"], 10)]);
        let meta = parse_torrent_meta(&bytes).unwrap();
        assert!(meta.album_files(&expected(&[])).is_none());
        assert!(
            !meta.holds_album(&expected(&[])),
            "an empty tracklist is never held",
        );
    }

    #[test]
    fn a_single_folder_rip_of_the_album_holds_it() {
        let bytes = torrent(
            "Artist - Album (2001) [FLAC]",
            &[
                (&["01 - Sunrise.flac"], 10),
                (&["02 - Moonlit Drive.flac"], 10),
                (&["cover.jpg"], 1),
            ],
        );
        let meta = parse_torrent_meta(&bytes).unwrap();
        assert!(
            meta.holds_album(&expected(&["Sunrise", "Moonlit Drive"])),
            "a rip of exactly the album holds it",
        );
    }

    #[test]
    fn a_torrent_of_a_format_the_import_refuses_does_not_hold_the_album() {
        for ext in ["ape", "wv", "aiff", "aif", "dsf", "dff"] {
            let one = format!("01 - Sunrise.{ext}");
            let two = format!("02 - Moonlit Drive.{ext}");
            let bytes = torrent(
                "Artist - Album (2001)",
                &[(&[one.as_str()], 10), (&[two.as_str()], 10)],
            );
            let meta = parse_torrent_meta(&bytes).unwrap();
            let album = expected(&["Sunrise", "Moonlit Drive"]);
            assert_eq!(
                (false, None),
                (meta.holds_album(&album), meta.album_files(&album)),
                "a rip in .{ext} lands no file, so it neither holds the album nor packs it",
            );
        }
    }

    #[test]
    fn a_multi_disc_rip_holds_the_album_across_its_disc_folders() {
        // No one folder is the album, so the pack selection refuses it; the
        // album is still all there.
        let bytes = torrent(
            "Artist - Album (2001) [FLAC]",
            &[
                (&["CD1", "01 - Sunrise.flac"], 10),
                (&["CD1", "02 - Moonlit Drive.flac"], 10),
                (&["CD2", "01 - Nightfall.flac"], 10),
                (&["CD2", "02 - Dawn Again.flac"], 10),
            ],
        );
        let meta = parse_torrent_meta(&bytes).unwrap();
        let album = expected(&["Sunrise", "Moonlit Drive", "Nightfall", "Dawn Again"]);
        assert_eq!(
            (None, true),
            (meta.album_files(&album), meta.holds_album(&album)),
            "no one disc folder is the album, yet the torrent holds it",
        );
    }

    #[test]
    fn an_edition_with_bonus_tracks_holds_the_album() {
        let bytes = torrent(
            "Artist - Album (2011 Deluxe Edition) [FLAC]",
            &[
                (&["01 - Sunrise.flac"], 10),
                (&["02 - Moonlit Drive.flac"], 10),
                (&["03 - Sunrise (Demo).flac"], 10),
            ],
        );
        let meta = parse_torrent_meta(&bytes).unwrap();
        assert!(
            meta.holds_album(&expected(&["Sunrise", "Moonlit Drive"])),
            "bonus tracks beside the album do not stop it being held",
        );
    }

    #[test]
    fn a_torrent_with_fewer_audio_files_than_tracks_does_not_hold_the_album() {
        // The album's singles: every file is one of its tracks, far too few.
        let bytes = torrent(
            "Artist - Album (2001) [FLAC]",
            &[(&["01 - Sunrise.flac"], 10), (&["cover.jpg"], 1)],
        );
        let meta = parse_torrent_meta(&bytes).unwrap();
        assert!(
            !meta.holds_album(&expected(&["Sunrise", "Moonlit Drive"])),
            "one track of two cannot be the album",
        );
    }

    #[test]
    fn a_torrent_of_another_tracklist_does_not_hold_the_album() {
        let bytes = torrent(
            "Artist - Album (2001) [FLAC]",
            &[(&["01 - Alpha.flac"], 10), (&["02 - Beta.flac"], 10)],
        );
        let meta = parse_torrent_meta(&bytes).unwrap();
        assert!(
            !meta.holds_album(&expected(&["Sunrise", "Moonlit Drive"])),
            "another tracklist of the same size is not the album",
        );
    }

    #[test]
    fn a_torrent_of_another_version_does_not_hold_the_album() {
        let bytes = torrent(
            "Artist - Album (Instrumentals) [FLAC]",
            &[
                (&["01 - Sunrise (Instrumental).flac"], 10),
                (&["02 - Moonlit Drive (Instrumental).flac"], 10),
            ],
        );
        let meta = parse_torrent_meta(&bytes).unwrap();
        assert!(
            !meta.holds_album(&expected(&["Sunrise", "Moonlit Drive"])),
            "files of another version are not the album's tracks",
        );
    }

    #[test]
    fn a_torrent_whose_files_credit_a_performer_holds_the_album() {
        let bytes = torrent(
            "Artist - Album (1963) [FLAC]",
            &[
                (&["01 - Adagio (London Symphony Orchestra).flac"], 10),
                (&["02 - Allegro (London Symphony Orchestra).flac"], 10),
            ],
        );
        let meta = parse_torrent_meta(&bytes).unwrap();
        assert!(
            meta.holds_album(&expected(&["Adagio", "Allegro"])),
            "a performer credit in the file names is not another version",
        );
    }

    #[test]
    fn a_file_list_holding_only_another_volume_does_not_hold_the_album() {
        let bytes = torrent(
            "Nightmares on Wax - The EXP Tapes Volume 7",
            &[(&["01 The EXP Tapes Volume 7.mp3"], 10)],
        );
        let meta = parse_torrent_meta(&bytes).unwrap();
        assert!(
            !meta.holds_album(&expected(&["The EXP Tapes: Volume 8"])),
            "volume 7 is not volume 8",
        );
    }
}
