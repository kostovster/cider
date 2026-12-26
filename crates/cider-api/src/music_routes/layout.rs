//! `GET /api/library/layout` — what a tidy-up would do with the music folders
//! as they lie now.

use std::path::{Path, PathBuf};

use axum::Json;
use axum::extract::State;
use cider_common::error::CiderError;
use cider_core::{MediaType, RootFolder};
use cider_import::music::tidy::{self, AlbumChange, Layout, Names, StayReason, StayingAlbum};
use cider_import::place;
use cider_storage::Storage;
use serde::Serialize;
use utoipa::ToSchema;

use crate::folder::FolderJudge;
use crate::import_error;
use crate::music_folders::{LeftOutFolder, MusicFolders};

/// What a tidy-up would do with the music folders. A folder is named below its
/// library folder, and each list goes by `folder` whatever its case: the lists
/// of albums that would change by artist and album, `staying` by where each
/// album lies now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct LibraryLayoutView {
    /// Albums that would change: those of `folders` and of `song_names`.
    pub albums: usize,
    /// Songs of them that would get another folder or name.
    pub songs: usize,
    /// The albums that would get another folder.
    pub folders: Vec<FolderChangeView>,
    /// The albums whose songs would only get other names.
    pub song_names: Vec<NameChangeView>,
    /// The albums that would stay as they are for a reason.
    pub staying: Vec<StayingAlbumView>,
    /// What the tidy-up may not touch.
    pub left_out: LeftOutView,
}

impl LibraryLayoutView {
    fn new(layout: Layout, left_out: Vec<LeftOutFolder>, library: &[RootFolder]) -> Self {
        let albums = layout.changes.len();
        let songs = layout.changes.iter().map(|change| change.songs).sum();
        let (names, moves): (Vec<_>, Vec<_>) = layout
            .changes
            .into_iter()
            .partition(|change| change.old_folders.is_empty());
        Self {
            albums,
            songs,
            folders: by_folder(
                moves
                    .iter()
                    .map(|change| FolderChangeView::new(change, library)),
                |change| &change.folder,
            ),
            song_names: by_folder(
                names
                    .into_iter()
                    .map(|change| NameChangeView::new(change, library)),
                |change| &change.folder,
            ),
            staying: by_folder(
                layout
                    .stays
                    .into_iter()
                    .map(|album| StayingAlbumView::new(album, library)),
                |album| &album.folder,
            ),
            left_out: LeftOutView {
                albums: layout.left_out,
                folders: left_out,
            },
        }
    }
}

/// An album that would get another folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct FolderChangeView {
    pub album_id: i64,
    /// The folders its songs would leave.
    pub old_folders: Vec<String>,
    /// The folder they would all lie in.
    pub folder: String,
    /// Songs that would get another folder or name.
    pub songs: usize,
}

impl FolderChangeView {
    fn new(change: &AlbumChange, library: &[RootFolder]) -> Self {
        Self {
            album_id: change.album_id,
            old_folders: change
                .old_folders
                .iter()
                .map(|folder| below(library, folder))
                .collect(),
            folder: below(library, &change.folder),
            songs: change.songs,
        }
    }
}

/// An album whose songs would only get other names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct NameChangeView {
    pub album_id: i64,
    /// The folder it is in and stays in.
    pub folder: String,
    /// Songs that would get another name.
    pub songs: usize,
    /// The name of one of them, below `folder`.
    pub old_name: String,
    /// The name that one would get.
    pub new_name: String,
}

impl NameChangeView {
    fn new(change: AlbumChange, library: &[RootFolder]) -> Self {
        Self {
            album_id: change.album_id,
            folder: below(library, &change.folder),
            songs: change.songs,
            old_name: change.example.old,
            new_name: change.example.new,
        }
    }
}

/// An album that would stay as it is, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct StayingAlbumView {
    pub album_id: i64,
    /// The folder of the album the reason is about; a whole path when it lies in
    /// no library folder.
    pub folder: String,
    pub reason: StayReasonView,
}

impl StayingAlbumView {
    fn new(album: StayingAlbum, library: &[RootFolder]) -> Self {
        Self {
            album_id: album.album_id,
            folder: below(library, &album.staying.folder),
            reason: album.staying.reason.into(),
        }
    }
}

/// Why an album would stay as it is. A `name` and a `first` are a file's name,
/// or its path below the album's folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StayReasonView {
    /// Its folder holds songs cider has no record of: `first` and `more` others.
    UnknownSongs { first: String, more: usize },
    /// The artists of these songs of a compilation are not known yet.
    UnknownArtists { first: String, more: usize },
    /// These songs carry the title of another song of the album.
    OtherTitles { first: String, more: usize },
    /// Two of its songs would get this name.
    NameWantedTwice { name: String },
    /// Another file has this name.
    NameHeld { name: String },
    /// This new name is too long.
    NameTooLong { name: String },
    /// This song is not on the disk.
    SongMissing { name: String },
    /// This is a link, or something else that is no plain file.
    NoPlainFile { name: String },
    /// This song lies in no library folder.
    OutsideLibrary { path: String },
    /// This song lies in another library folder than its artist's.
    OtherLibraryFolder { path: String },
    /// The disk refused to link this new name.
    LinkRefused { name: String },
    /// The disk did not let cider read its files.
    Unreadable,
    /// The album changed while it was being moved.
    Changed,
}

impl From<StayReason> for StayReasonView {
    fn from(reason: StayReason) -> Self {
        match reason {
            StayReason::UnknownSongs(Names { first, more }) => Self::UnknownSongs { first, more },
            StayReason::UnknownArtists(Names { first, more }) => {
                Self::UnknownArtists { first, more }
            }
            StayReason::OtherTitles(Names { first, more }) => Self::OtherTitles { first, more },
            StayReason::NameWantedTwice(name) => Self::NameWantedTwice { name },
            StayReason::NameHeld(name) => Self::NameHeld { name },
            StayReason::NameTooLong(name) => Self::NameTooLong { name },
            StayReason::SongMissing(name) => Self::SongMissing { name },
            StayReason::NoPlainFile(name) => Self::NoPlainFile { name },
            StayReason::OutsideLibrary(path) => Self::OutsideLibrary { path },
            StayReason::OtherLibraryFolder(path) => Self::OtherLibraryFolder { path },
            StayReason::LinkRefused(name) => Self::LinkRefused { name },
            StayReason::Unreadable => Self::Unreadable,
            StayReason::Changed => Self::Changed,
        }
    }
}

/// The library folders a tidy-up leaves alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct LeftOutView {
    /// Albums with a song in, or whose new folder would lie in, one of
    /// `folders`; none of them is in another list.
    pub albums: usize,
    /// Each with its reason, in library-folder order.
    pub folders: Vec<LeftOutFolder>,
}

fn below(library: &[RootFolder], folder: &Path) -> String {
    place::owning_root(library, MediaType::Music, folder)
        .and_then(|root| folder.strip_prefix(&root.path).ok())
        .unwrap_or(folder)
        .to_string_lossy()
        .into_owned()
}

// As a path, `Air/Moon` stands before `Air Liquide/Sun`; as text it would not.
fn by_folder<I, F>(rows: I, folder: F) -> Vec<I::Item>
where
    I: Iterator,
    F: Fn(&I::Item) -> &str,
{
    let mut rows: Vec<I::Item> = rows.collect();
    rows.sort_by_cached_key(|row| PathBuf::from(folder(row).to_lowercase()));
    rows
}

/// `GET /api/library/layout` — every album holding files, planned as a tidy-up
/// of the music folders would, with nothing changed.
///
/// An album already in its folder and under its names is in no list.
#[utoipa::path(
    get, path = "/api/library/layout", tag = "library",
    responses((status = 200, description = "What a tidy-up would change and what stays", body = LibraryLayoutView))
)]
pub async fn get_library_layout(
    State(storage): State<Storage>,
    State(judge): State<FolderJudge>,
) -> Result<Json<LibraryLayoutView>, CiderError> {
    let library = storage.root_folders().list().await?;
    let music = MusicFolders::judge(&storage, &judge)
        .await
        .map_err(import_error::map_import_error)?;
    let layout = tidy::preview(&storage, &music.library)
        .await
        .map_err(import_error::map_import_error)?;
    Ok(Json(LibraryLayoutView::new(
        layout,
        music.left_out,
        &library,
    )))
}

#[cfg(test)]
mod test {
    use cider_import::music::tidy::{Names, StayReason};
    use serde_json::{Value, json};

    use super::StayReasonView;

    #[test]
    fn every_reason_to_stay_has_a_kind_of_its_own_and_says_what_it_is_about() {
        let two_more = || Names {
            first: "01.flac".to_owned(),
            more: 2,
        };
        let file = || "01.flac".to_owned();
        let path = || "/elsewhere/01.flac".to_owned();
        let served = [
            StayReason::UnknownSongs(two_more()),
            StayReason::UnknownArtists(two_more()),
            StayReason::OtherTitles(two_more()),
            StayReason::NameWantedTwice(file()),
            StayReason::NameHeld(file()),
            StayReason::NameTooLong(file()),
            StayReason::SongMissing(file()),
            StayReason::NoPlainFile(file()),
            StayReason::OutsideLibrary(path()),
            StayReason::OtherLibraryFolder(path()),
            StayReason::LinkRefused(file()),
            StayReason::Unreadable,
            StayReason::Changed,
        ]
        .map(|reason| json!(StayReasonView::from(reason)));

        let several = |kind: &str| json!({"kind": kind, "first": "01.flac", "more": 2});
        let named = |kind: &str| json!({"kind": kind, "name": "01.flac"});
        let whole = |kind: &str| json!({"kind": kind, "path": "/elsewhere/01.flac"});
        let expected: [Value; 13] = [
            several("unknown_songs"),
            several("unknown_artists"),
            several("other_titles"),
            named("name_wanted_twice"),
            named("name_held"),
            named("name_too_long"),
            named("song_missing"),
            named("no_plain_file"),
            whole("outside_library"),
            whole("other_library_folder"),
            named("link_refused"),
            json!({"kind": "unreadable"}),
            json!({"kind": "changed"}),
        ];
        assert_eq!(expected, served);
    }
}
