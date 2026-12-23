//! The names a Soulseek peer gives its folders and files, and where cider puts them.

use std::collections::BTreeSet;

use cider_common::path::sanitise_component;
use cider_common::slsk::{self, SEPARATORS};

const LOCAL_SEPARATOR: char = '/';
const DISC_FOLDER: &str = "Disc ";

/// A peer directory as part of an album batch: a disc folder (`<album>\CD1`)
/// belongs to its parent album folder, any other directory is an album folder
/// of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AlbumFolder<'dir> {
    album: &'dir str,
    disc: Option<u16>,
}

impl<'dir> AlbumFolder<'dir> {
    #[must_use]
    pub fn of(directory: &'dir str) -> Self {
        let directory = directory.trim_end_matches(SEPARATORS);
        directory
            .rsplit_once(SEPARATORS)
            .and_then(|(parent, name)| {
                let album = parent.trim_end_matches(SEPARATORS);
                (!album.is_empty())
                    .then_some(album)
                    .zip(cider_core::disc_folder_number(name))
            })
            .map_or(
                Self {
                    album: directory,
                    disc: None,
                },
                |(album, disc)| Self {
                    album,
                    disc: Some(disc),
                },
            )
    }

    /// The album folder's remote path, without trailing separators.
    #[must_use]
    pub const fn album(&self) -> &'dir str {
        self.album
    }

    /// The album folder's own name: its remote path's last component.
    #[must_use]
    pub fn name(&self) -> &'dir str {
        last_component(self.album)
    }

    /// The disc the directory holds, when it is a disc folder of its album.
    #[must_use]
    pub const fn disc(&self) -> Option<u16> {
        self.disc
    }

    /// Whether two distinct `directories` are disc folders of one album with
    /// one disc number.
    #[must_use]
    pub fn repeat_a_disc<I>(directories: I) -> bool
    where
        I: IntoIterator<Item = &'dir str>,
    {
        let discs: BTreeSet<(&str, u16, &str)> = directories
            .into_iter()
            .filter_map(|directory| {
                let folder = Self::of(directory);
                folder
                    .disc()
                    .map(|disc| (folder.album, disc, directory.trim_end_matches(SEPARATORS)))
            })
            .collect();
        let numbers: BTreeSet<(&str, u16)> = discs
            .iter()
            .map(|&(album, disc, _directory)| (album, disc))
            .collect();
        numbers.len() < discs.len()
    }

    // An album path already folded: its last component is never read as a disc.
    pub(super) const fn whole(album: &'dir str) -> Self {
        Self { album, disc: None }
    }

    // Built only from a sanitised last component and cider's own disc folder
    // name, so slskd's path sanitising leaves it as is and no peer text reaches
    // a local path as a separator or traversal token.
    pub(super) fn destination(&self) -> String {
        let album = sanitise_component(self.name());
        match self.disc {
            Some(disc) => format!("{album}{LOCAL_SEPARATOR}{DISC_FOLDER}{disc}"),
            None => album,
        }
    }
}

/// One file a peer path names: the folder before the path's last separator,
/// and the bare file name after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerFile<'path> {
    folder: &'path str,
    name: &'path str,
}

impl<'path> PeerFile<'path> {
    /// The peer folder holding the file.
    #[must_use]
    pub const fn folder(&self) -> &'path str {
        self.folder
    }

    /// The file's bare name in its folder.
    #[must_use]
    pub const fn name(&self) -> &'path str {
        self.name
    }

    /// The file `path` names, or `None` when it names no bare file in a folder.
    #[must_use]
    pub fn of(path: &'path str) -> Option<Self> {
        path.rsplit_once(SEPARATORS)
            .filter(|(folder, name)| {
                !folder.trim_end_matches(SEPARATORS).is_empty() && is_bare_name(name)
            })
            .map(|(folder, name)| Self { folder, name })
    }

    /// The file's path relative to the content path of the album batch its
    /// folder belongs to.
    #[must_use]
    pub fn content_file(&self) -> String {
        AlbumFolder::of(self.folder).disc.map_or_else(
            || self.name.to_owned(),
            |disc| format!("{DISC_FOLDER}{disc}{LOCAL_SEPARATOR}{}", self.name),
        )
    }
}

/// Whether `name` is one plain path component: not empty, not `.` or `..`,
/// and holding neither `/` nor `\`.
#[must_use]
pub fn is_bare_name(name: &str) -> bool {
    // A peer listing a name with a separator or a traversal segment would
    // otherwise point the enqueue at an arbitrary remote path.
    !name.is_empty() && !name.contains(SEPARATORS) && name != "." && name != ".."
}

/// Whether `external_id` is a Soulseek batch handle (`slsk://<peer>/<folder>`)
/// rather than another client's handle, such as a qBittorrent info-hash.
#[must_use]
pub fn is_soulseek_handle(external_id: &str) -> bool {
    external_id.starts_with(slsk::SCHEME)
}

// slskd's directory endpoint returns each file's name RELATIVE to the requested folder, while the transfers enqueue endpoint wants the FULL remote path.
pub(super) fn join_remote_path(remote_dir: &str, filename: &str) -> String {
    let dir = remote_dir.trim_end_matches(SEPARATORS);
    format!(r"{dir}\{filename}")
}

// The comparison is otherwise exact, since a peer response is untrusted and a near-miss is refused rather than guessed at.
pub(super) fn dir_names_match(requested: &str, listing_name: &str) -> bool {
    requested.trim_end_matches(SEPARATORS) == listing_name.trim_end_matches(SEPARATORS)
}

// slskd paths are Windows-style, and slskd itself splits on both when it names local files.
pub(super) fn last_component(path: &str) -> &str {
    path.rsplit(SEPARATORS).next().unwrap_or(path)
}

#[cfg(test)]
mod test {
    use crate::soulseek::test::batch_external_id;

    use super::{AlbumFolder, PeerFile, is_bare_name, is_soulseek_handle};

    #[test]
    fn an_album_folder_is_named_by_its_last_component_its_disc_folders_by_the_album() {
        assert_eq!(
            [
                "Artist - Album",
                "Artist - Album",
                "Artist - Album",
                "Artist - Album"
            ],
            [
                AlbumFolder::of(r"@@share\Music\Artist - Album").name(),
                AlbumFolder::of("Share/Artist - Album/").name(),
                AlbumFolder::of(r"@@share\Artist - Album\CD2").name(),
                AlbumFolder::of("Artist - Album").name(),
            ],
            "a folder's name is its last component, a disc folder's its album folder's",
        );
    }

    #[test]
    fn safe_listing_name_accepts_bare_components_and_rejects_traversal_shapes() {
        // A legitimate directory-listing entry is a bare filename (the live
        // shape) — including leading-dot and drive-letter-looking names that carry
        // no separator.
        assert!(is_bare_name("01.flac"));
        assert!(is_bare_name("..flac"));
        assert!(is_bare_name("X: The Album.flac"));
        // Anything carrying a separator or a `.`/`..` traversal segment is refused.
        assert!(!is_bare_name(r"..\..\evil.flac"));
        assert!(!is_bare_name("../evil.flac"));
        assert!(!is_bare_name(r"Album\01.flac"));
        assert!(!is_bare_name("Album/01.flac"));
        assert!(!is_bare_name(r"\\server\share\x.flac"));
        assert!(!is_bare_name(r"C:\Windows\x.flac"));
        assert!(!is_bare_name(".."));
        assert!(!is_bare_name("."));
        assert!(!is_bare_name(""));
    }

    #[test]
    fn only_a_batch_external_id_is_a_soulseek_handle() {
        assert_eq!(
            (true, false),
            (
                is_soulseek_handle(&batch_external_id("Peer", r"Music\Album")),
                is_soulseek_handle("0123456789abcdef0123456789abcdef01234567"),
            )
        );
    }

    #[test]
    fn a_peer_file_path_splits_at_its_last_separator_of_either_kind() {
        let split = |path| PeerFile::of(path).map(|file| (file.folder(), file.name()));
        assert_eq!(
            (
                Some((r"@@abc\Music\Comp", "05 - Five.flac")),
                Some(("Music/Comp", "05 - Five.flac")),
                None,
                None,
            ),
            (
                split(r"@@abc\Music\Comp\05 - Five.flac"),
                split("Music/Comp/05 - Five.flac"),
                split(r"Music\Comp\"),
                split(r"Music\Comp\.."),
            ),
            "the last separator of either kind splits folder from file; a folder or `..` names no file",
        );
    }
}
