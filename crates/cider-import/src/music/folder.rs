//! The folder an album's files lie in or land in.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::path::{Path, PathBuf};

use cider_core::{Album, Artist, MediaType, Track};
use cider_storage::Storage;

use super::duplicates;
use super::settling::TitlePlacement;
use crate::error::ImportError;
use crate::landing;
use crate::naming::{self, FolderMark, album_destination_dir};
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
    async fn read(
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

// Each album's folder as a pass first read it, read once per album however
// many files of the pass land on it.
#[derive(Default)]
pub struct AlbumHomes {
    by_album: BTreeMap<i64, LandingFolder>,
}

impl AlbumHomes {
    pub async fn of(
        &mut self,
        storage: &Storage,
        album: &Album,
        context: &AlbumContext,
    ) -> Result<&LandingFolder, ImportError> {
        Ok(match self.by_album.entry(album.id) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry
                .insert(LandingFolder::read(storage, album, &context.artist, &context.root).await?),
        })
    }
}

pub async fn scheme_folder(
    storage: &Storage,
    album: &Album,
    artist: &Artist,
    root: &Path,
) -> Result<PathBuf, ImportError> {
    let artist_albums = storage.albums().by_artist(album.artist_id).await?;
    Ok(album_destination_dir(
        root,
        &artist.name,
        &album.title,
        album.released_at.map(naming::year_of),
        artist.is_various_artists(),
        FolderMark::of(album, &artist_albums).as_ref(),
    ))
}

#[cfg(test)]
mod test {
    use std::path::PathBuf;

    use cider_core::ReleaseType;
    use cider_storage::NewAlbum;
    use cider_storage::test_util::{TestStorage, storage};

    use super::{AlbumContext, AlbumHomes, LandingFolder};
    use crate::music::album_fixture::seed_track;

    fn scheme_of(folder: &LandingFolder) -> Option<PathBuf> {
        match folder {
            LandingFolder::Scheme(folder) => Some(folder.clone()),
            LandingFolder::Home(_) => None,
        }
    }

    #[tokio::test]
    async fn a_pass_keeps_the_folder_it_first_read_for_an_album_with_no_file() {
        let TestStorage { storage, dir: _db } = storage().await;
        let (album_id, _track_id) = seed_track(&storage).await;
        let album = storage
            .albums()
            .by_id(album_id)
            .await
            .expect("album reads")
            .expect("album");
        let context = AlbumContext {
            artist: storage
                .artists()
                .by_id(album.artist_id)
                .await
                .expect("artist reads")
                .expect("artist"),
            root: PathBuf::from("/music"),
            release_group_mbid: None,
        };
        let mut homes = AlbumHomes::default();
        let first = scheme_of(homes.of(&storage, &album, &context).await.expect("first"));
        storage
            .albums()
            .create(&NewAlbum {
                artist_id: album.artist_id,
                mb_id: None,
                title: "OK Computer".to_owned(),
                release_type: ReleaseType::Single,
                released_at: None,
                monitored: true,
            })
            .await
            .expect("sibling");

        let later = scheme_of(homes.of(&storage, &album, &context).await.expect("later"));
        let next_pass = scheme_of(
            AlbumHomes::default()
                .of(&storage, &album, &context)
                .await
                .expect("next pass"),
        );

        assert_eq!(
            (
                Some(PathBuf::from("/music/Radiohead/OK Computer")),
                Some(PathBuf::from("/music/Radiohead/OK Computer")),
                Some(PathBuf::from("/music/Radiohead/OK Computer [Album]")),
            ),
            (first, later, next_pass),
            "a sibling added mid-pass moves no later file of the pass; the next pass reads it",
        );
        storage.close().await;
    }
}
