//! The folder an album's files lie in or land in.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use cider_core::{Album, Artist, MediaType, Track};
use cider_storage::{Storage, StorageError};

use super::duplicates;
use super::settling::TitlePlacement;
use crate::error::ImportError;
use crate::landing;
use crate::naming::{self, FolderMark};
use crate::place::{Destination, TitleFolder};

pub struct AlbumContext {
    pub artist: Artist,
    pub root: PathBuf,
    pub release_group_mbid: Option<String>,
}

impl AlbumContext {
    pub fn compilation(&self) -> bool {
        self.artist.is_various_artists()
    }
}

pub enum LandingFolder {
    Home(TitleFolder),
    Scheme(PathBuf),
}

impl LandingFolder {
    pub async fn read(
        storage: &Storage,
        album: &Album,
        artist: &Artist,
        root: &Path,
    ) -> Result<Self, ImportError> {
        Ok(match duplicates::album_folder(storage, album.id).await? {
            Some(home) => Self::Home(home),
            None => Self::Scheme(scheme_folder(storage, album, artist, root).await?),
        })
    }
}

pub struct AlbumFolder {
    folder: LandingFolder,
    pub roots: Vec<PathBuf>,
}

impl AlbumFolder {
    pub async fn read(
        storage: &Storage,
        album: &Album,
        artist: &Artist,
        root: &Path,
    ) -> Result<Self, ImportError> {
        Ok(Self {
            roots: storage.root_folders().paths_for(MediaType::Music).await?,
            folder: LandingFolder::read(storage, album, artist, root).await?,
        })
    }

    pub fn destination(
        &self,
        placement: &TitlePlacement<'_>,
        track: &Track,
        extension: &str,
        track_artist: Option<&str>,
    ) -> Result<Destination, ImportError> {
        let name = placement.track_file_name(extension, track, track_artist);
        let home = match &self.folder {
            LandingFolder::Home(home) => home.clone(),
            LandingFolder::Scheme(folder) => {
                let scheme = folder.join(&name);
                TitleFolder::of(MediaType::Music, &scheme, &self.roots).ok_or_else(|| {
                    ImportError::InvalidReference {
                        kind: "root_folder",
                        detail: format!("{} lies under no music root folder", scheme.display()),
                    }
                })?
            }
        };
        let path = home.path().join(name);
        Destination::in_home(home, &path).map_err(|overlong| landing::too_long(&overlong))
    }
}

pub async fn scheme_folder(
    storage: &Storage,
    album: &Album,
    artist: &Artist,
    root: &Path,
) -> Result<PathBuf, ImportError> {
    let albums = ArtistAlbums::read(storage, album.artist_id).await?;
    Ok(albums.scheme_folder(album, artist, root))
}

/// Every album of one artist, by the name its folder has without a mark.
pub struct ArtistAlbums {
    artist_id: i64,
    by_name: BTreeMap<String, Vec<Album>>,
}

impl ArtistAlbums {
    pub async fn read(storage: &Storage, artist_id: i64) -> Result<Self, StorageError> {
        let mut by_name: BTreeMap<String, Vec<Album>> = BTreeMap::new();
        for album in storage.albums().by_artist(artist_id).await? {
            by_name
                .entry(naming::album_folder_of(&album, None))
                .or_default()
                .push(album);
        }
        Ok(Self { artist_id, by_name })
    }

    pub const fn are_of(&self, artist_id: i64) -> bool {
        self.artist_id == artist_id
    }

    /// The scheme's folder in `root` for `album`, one of these albums, by
    /// `artist`.
    pub fn scheme_folder(&self, album: &Album, artist: &Artist, root: &Path) -> PathBuf {
        debug_assert!(
            self.are_of(album.artist_id),
            "precondition: the album is one of its artist's",
        );
        let same_named = self
            .by_name
            .get(&naming::album_folder_of(album, None))
            .map_or(&[][..], Vec::as_slice);
        naming::album_destination_dir(
            root,
            &artist.name,
            &album.title,
            album.released_at.map(naming::year_of),
            artist.is_various_artists(),
            FolderMark::of(album, same_named).as_ref(),
        )
    }
}
