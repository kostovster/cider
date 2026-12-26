//! A title and the grab behind its download, its root folder and quality profile,
//! and an album, its artist and its tracks, looked up by id.

use std::path::PathBuf;

use cider_core::{Album, Artist, GrabTargetKind, MediaType, QualityProfile, RootFolder, Track};
use cider_storage::{GrabTarget, Storage};

use crate::error::ImportError;

const TRACK: &str = "track";
const ROOT_FOLDER: &str = "root_folder";
const QUALITY_PROFILE: &str = "quality_profile";

/// The quality profile `id`.
///
/// # Errors
/// [`ImportError::InvalidReference`] when no such profile exists, or
/// [`ImportError::Storage`] on a persistence failure.
pub async fn quality_profile(storage: &Storage, id: i64) -> Result<QualityProfile, ImportError> {
    storage
        .quality_profiles()
        .by_id(id)
        .await?
        .map(|record| record.profile)
        .ok_or_else(|| ImportError::InvalidReference {
            kind: QUALITY_PROFILE,
            detail: format!("quality profile {id} does not exist"),
        })
}

/// Succeeds when the quality profile `id` exists and is a `media` profile.
///
/// # Errors
/// [`ImportError::InvalidReference`] when no such profile exists or it is of
/// another media type, or [`ImportError::Storage`] on a persistence failure.
pub async fn require_quality_profile(
    storage: &Storage,
    id: i64,
    media: MediaType,
) -> Result<(), ImportError> {
    let actual = quality_profile(storage, id).await?.media_type;
    (actual == media)
        .then_some(())
        .ok_or_else(|| ImportError::InvalidReference {
            kind: QUALITY_PROFILE,
            detail: format!("quality profile {id} is a {actual} profile, not a {media} profile"),
        })
}

/// Succeeds while `title` is in the library and the grab `grab_id` behind its
/// download, when there is one, is open.
///
/// # Errors
/// The title's own not-found [`ImportError`] once it is gone,
/// [`ImportError::GrabEnded`] once the grab ended, or [`ImportError::Storage`] on
/// a persistence failure.
pub async fn require_awaited(
    storage: &Storage,
    title: GrabTarget,
    grab_id: Option<i64>,
) -> Result<(), ImportError> {
    let id = title.id;
    let (held, gone) = match title.kind {
        GrabTargetKind::Movie => (
            storage.movies().by_id(id).await?.is_some(),
            ImportError::MovieNotFound { id },
        ),
        GrabTargetKind::Series => (
            storage.series().by_id(id).await?.is_some(),
            ImportError::SeriesNotFound { id },
        ),
        GrabTargetKind::Album => (
            storage.albums().by_id(id).await?.is_some(),
            ImportError::AlbumNotFound { id },
        ),
    };
    let ended = match grab_id {
        Some(id) => storage
            .grab_history()
            .by_id(id)
            .await?
            .is_none_or(|grab| grab.is_terminal())
            .then_some(ImportError::GrabEnded { id }),
        None => None,
    };
    (!held).then_some(gone).or(ended).map_or(Ok(()), Err)
}

/// The artist `album` belongs to.
///
/// # Errors
/// [`ImportError::AlbumNotFound`] naming the album when its artist is absent,
/// or [`ImportError::Storage`] on a persistence failure.
pub async fn album_artist(storage: &Storage, album: &Album) -> Result<Artist, ImportError> {
    storage
        .artists()
        .by_id(album.artist_id)
        .await?
        .ok_or(ImportError::AlbumNotFound { id: album.id })
}

/// The album `id`.
///
/// # Errors
/// [`ImportError::AlbumNotFound`] when no such album exists, or
/// [`ImportError::Storage`] on a persistence failure.
pub(crate) async fn album(storage: &Storage, id: i64) -> Result<Album, ImportError> {
    storage
        .albums()
        .by_id(id)
        .await?
        .ok_or(ImportError::AlbumNotFound { id })
}

/// The track `id` of album `album_id`.
///
/// # Errors
/// [`ImportError::AlbumNotFound`] when no such album exists,
/// [`ImportError::InvalidReference`] when it lists no such track, or
/// [`ImportError::Storage`] on a persistence failure.
pub(crate) async fn track(storage: &Storage, album_id: i64, id: i64) -> Result<Track, ImportError> {
    let listed = storage
        .tracks()
        .by_id(id)
        .await?
        .filter(|track| track.album_id == album_id);
    match listed {
        Some(track) => Ok(track),
        None => album(storage, album_id).await.and_then(|album| {
            Err(ImportError::InvalidReference {
                kind: TRACK,
                detail: format!("track {id} is not on album {}", album.id),
            })
        }),
    }
}

/// The path of the root folder `id`.
///
/// # Errors
/// [`ImportError::InvalidReference`] when no such root folder exists, or
/// [`ImportError::Storage`] on a persistence failure.
pub(crate) async fn root_path(storage: &Storage, id: i64) -> Result<PathBuf, ImportError> {
    root_folder(storage, id)
        .await
        .map(|folder| PathBuf::from(folder.path))
}

/// Succeeds when the root folder `id` exists and is a `media` folder.
///
/// # Errors
/// [`ImportError::InvalidReference`] when no such root folder exists or it is
/// of another media type, or [`ImportError::Storage`] on a persistence failure.
pub async fn require_root_folder(
    storage: &Storage,
    id: i64,
    media: MediaType,
) -> Result<(), ImportError> {
    let actual = root_folder(storage, id).await?.media_type;
    (actual == media)
        .then_some(())
        .ok_or_else(|| ImportError::InvalidReference {
            kind: ROOT_FOLDER,
            detail: format!("root folder {id} is a {actual} folder, not a {media} folder"),
        })
}

async fn root_folder(storage: &Storage, id: i64) -> Result<RootFolder, ImportError> {
    storage
        .root_folders()
        .by_id(id)
        .await?
        .ok_or_else(|| ImportError::InvalidReference {
            kind: ROOT_FOLDER,
            detail: format!("root folder {id} does not exist"),
        })
}

#[cfg(test)]
mod test {
    use std::fmt::Debug;
    use std::path::PathBuf;

    use cider_core::MediaType;
    use cider_storage::test_util::{TestStorage, storage};
    use cider_storage::{NewRootFolder, Storage};
    use jiff::Timestamp;

    use super::{quality_profile, require_quality_profile, require_root_folder, root_path};
    use crate::error::ImportError;

    const ABSENT: i64 = 9_999;

    #[tokio::test]
    async fn an_absent_reference_does_not_exist() {
        let TestStorage { storage, dir: _dir } = storage().await;

        let answers = (
            invalid(root_path(&storage, ABSENT).await),
            invalid(require_root_folder(&storage, ABSENT, MediaType::Movies).await),
            invalid(quality_profile(&storage, ABSENT).await),
            invalid(require_quality_profile(&storage, ABSENT, MediaType::Movies).await),
        );

        assert_eq!(
            (
                ("root_folder", "root folder 9999 does not exist".to_owned()),
                ("root_folder", "root folder 9999 does not exist".to_owned()),
                (
                    "quality_profile",
                    "quality profile 9999 does not exist".to_owned()
                ),
                (
                    "quality_profile",
                    "quality profile 9999 does not exist".to_owned()
                ),
            ),
            answers,
        );
    }

    #[tokio::test]
    async fn a_reference_of_another_media_type_is_refused() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let root = tv_root(&storage).await;
        let profile = tv_profile(&storage).await;

        let answers = (
            invalid(require_root_folder(&storage, root, MediaType::Movies).await),
            invalid(require_quality_profile(&storage, profile, MediaType::Movies).await),
        );

        assert_eq!(
            (
                (
                    "root_folder",
                    format!("root folder {root} is a tv folder, not a movies folder"),
                ),
                (
                    "quality_profile",
                    format!("quality profile {profile} is a tv profile, not a movies profile"),
                ),
            ),
            answers,
        );
    }

    #[tokio::test]
    async fn a_reference_of_the_media_type_passes() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let root = tv_root(&storage).await;
        let profile = tv_profile(&storage).await;

        let answers = (
            require_root_folder(&storage, root, MediaType::Tv)
                .await
                .ok(),
            require_quality_profile(&storage, profile, MediaType::Tv)
                .await
                .ok(),
            quality_profile(&storage, profile)
                .await
                .map(|found| found.media_type)
                .ok(),
        );

        assert_eq!((Some(()), Some(()), Some(MediaType::Tv)), answers);
    }

    #[tokio::test]
    async fn root_path_is_the_stored_path() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let root = tv_root(&storage).await;

        assert_eq!(
            PathBuf::from("/library/tv"),
            root_path(&storage, root)
                .await
                .expect("a stored root's path reads"),
        );
    }

    fn invalid<T>(answer: Result<T, ImportError>) -> (&'static str, String)
    where
        T: Debug,
    {
        match answer {
            Err(ImportError::InvalidReference { kind, detail }) => (kind, detail),
            other => panic!("expected an invalid reference, got {other:?}"),
        }
    }

    async fn tv_root(storage: &Storage) -> i64 {
        storage
            .root_folders()
            .create(&NewRootFolder {
                path: "/library/tv".to_owned(),
                media_type: MediaType::Tv,
                created_at: Timestamp::now(),
            })
            .await
            .expect("a tv root folder inserts")
            .id
    }

    async fn tv_profile(storage: &Storage) -> i64 {
        storage
            .quality_profiles()
            .default_for(MediaType::Tv)
            .await
            .expect("the default lookup reads storage")
            .expect("a seeded tv profile")
    }
}
