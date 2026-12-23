//! The video files a title holds, as the imports, the scan and the search read
//! them: the tier each is weighed at, which of them are extras, and the better
//! copy the title may take over them.

use std::path::Path;

use cider_core::{BetterCopy, EpisodeFile, Movie, MovieFile, QualityProfile, QualityTier};
use cider_storage::{CopySettled, HeldEpisodeFile, Storage};
use jiff::Timestamp;

use crate::error::ImportError;
use crate::{landing, length, settle};

const EXTRAS_FOLDERS: [&str; 9] = [
    "extras",
    "featurettes",
    "behind the scenes",
    "deleted scenes",
    "interviews",
    "scenes",
    "shorts",
    "trailers",
    "other",
];

/// A recorded video file's row.
pub trait VideoRow: Clone + Send + Sync {
    fn path(&self) -> &str;
    fn recorded_tier(&self) -> QualityTier;
    fn size_bytes(&self) -> u64;
    fn grab_id(&self) -> Option<i64>;
    fn recorded_at(&self) -> Timestamp;
    /// How many leaves the file was made for, as its name says.
    fn leaves_named(&self) -> usize;
}

impl VideoRow for MovieFile {
    fn path(&self) -> &str {
        &self.path
    }

    fn recorded_tier(&self) -> QualityTier {
        self.quality
    }

    fn size_bytes(&self) -> u64 {
        self.size_bytes
    }

    fn grab_id(&self) -> Option<i64> {
        self.grab_id
    }

    fn recorded_at(&self) -> Timestamp {
        self.added_at
    }

    fn leaves_named(&self) -> usize {
        1
    }
}

impl VideoRow for EpisodeFile {
    fn path(&self) -> &str {
        &self.path
    }

    fn recorded_tier(&self) -> QualityTier {
        self.quality.unwrap_or(QualityTier::Unknown)
    }

    fn size_bytes(&self) -> u64 {
        self.size_bytes
    }

    fn grab_id(&self) -> Option<i64> {
        self.grab_id
    }

    fn recorded_at(&self) -> Timestamp {
        self.imported_at
    }

    fn leaves_named(&self) -> usize {
        cider_parser::episode_name_of(&landing::file_stem_lossy(Path::new(&self.path)))
            .map_or(1, |name| name.episode_count())
    }
}

/// The files `episode_ids` hold outside any extras folder, each with every
/// episode it backs, newest first.
///
/// # Errors
/// [`ImportError`] when storage fails.
pub async fn held_outside_extras(
    storage: &Storage,
    episode_ids: &[i64],
) -> Result<Vec<HeldEpisodeFile>, ImportError> {
    let mut held = storage
        .episode_files()
        .held_by_episodes(episode_ids)
        .await?;
    held.retain(|held| !is_extra(Path::new(&held.file.path)));
    Ok(held)
}

/// The tiers an import's upgrade gate reads `held` at, the rows in an extras
/// folder left out.
pub fn held_tiers<Row>(held: &[Row]) -> impl Iterator<Item = QualityTier> + use<'_, Row>
where
    Row: VideoRow,
{
    held.iter()
        .filter(|row| !is_extra(Path::new(row.path())))
        .map(row_tier)
}

/// The better copy `episode` may take under `profile` over the files of `held`
/// that back it, weighed as an import of that episode alone weighs them.
///
/// `None` when it keeps them, one of a container that states no length among
/// them included.
pub fn episode_better_copy(
    profile: &QualityProfile,
    held: &[HeldEpisodeFile],
    episode: i64,
) -> Option<BetterCopy> {
    let backing: Vec<EpisodeFile> = held
        .iter()
        .filter(|held| held.episodes.contains(&episode))
        .map(|held| held.file.clone())
        .collect();
    better_copy(profile, &backing).filter(|_better| could_state_theirs(profile, &backing))
}

/// The better copy `movie` may take under `profile` over its files `held`.
///
/// `None` when it keeps them, one of a container that states no length among
/// them included, but for a movie with a stored runtime.
pub fn movie_better_copy(
    profile: &QualityProfile,
    held: &[MovieFile],
    movie: &Movie,
) -> Option<BetterCopy> {
    better_copy(profile, held).filter(|_better| {
        length::stored_runtime(movie).is_some() || could_state_theirs(profile, held)
    })
}

/// The `copy_settled` events of a file landed at `landed`: one `replaced` per
/// file it replaced, then one `kept_beside` per held file it lands beside.
pub fn landing_events<Row>(landed: &Path, replaced: &[Row], beside: &[Row]) -> Vec<CopySettled>
where
    Row: VideoRow,
{
    let landed = landing::display(landed);
    replaced
        .iter()
        .map(|replaced| CopySettled::Replaced {
            replaced: replaced.path().to_owned(),
            kept: landed.clone(),
        })
        .chain(beside.iter().map(|held| CopySettled::KeptBeside {
            landed: landed.clone(),
            beside: held.path().to_owned(),
        }))
        .collect()
}

/// The effective tier `row`'s file is weighed at.
pub fn row_tier<Row>(row: &Row) -> QualityTier
where
    Row: VideoRow,
{
    settle::effective_tier(Some(row.recorded_tier()), Path::new(row.path()))
}

/// Whether the video at `path` lies in one of Plex's local-extras folders
/// (`Extras`, `Featurettes`, `Trailers`, …), which the settle never touches.
#[must_use]
pub fn is_extra(path: &Path) -> bool {
    path.parent()
        .and_then(Path::file_name)
        .and_then(|folder| folder.to_str())
        .is_some_and(|folder| {
            EXTRAS_FOLDERS
                .iter()
                .any(|extras| extras.eq_ignore_ascii_case(folder))
        })
}

/// The tier a video file adopted where it lies is recorded at: its effective
/// tier, or [`QualityTier::Unknown`] when it lies in a Plex extras folder.
#[must_use]
pub fn adopted_tier(path: &Path) -> QualityTier {
    if is_extra(path) {
        QualityTier::Unknown
    } else {
        settle::effective_tier(None, path)
    }
}

fn better_copy<Row>(profile: &QualityProfile, held: &[Row]) -> Option<BetterCopy>
where
    Row: VideoRow,
{
    profile
        .best_held(held_tiers(held))
        .and_then(|best| profile.better_copy(best).ok())
}

// Whether each file a better copy would replace is of a container that states a
// length, which the import would hold the copy to. No file is opened.
fn could_state_theirs<Row>(profile: &QualityProfile, held: &[Row]) -> bool
where
    Row: VideoRow,
{
    held.iter()
        .filter(|row| !is_extra(Path::new(row.path())) && profile.ranks(row_tier(*row)))
        .all(|row| settle::states_a_length(Path::new(row.path())))
}

#[cfg(test)]
mod test {
    use std::path::Path;

    use cider_core::{EpisodeFile, MediaType, ProfileLanguage, QualityProfile, QualityTier};
    use cider_storage::HeldEpisodeFile;
    use cider_storage::test_util::at;

    use super::{episode_better_copy, is_extra};

    #[test]
    fn a_video_in_a_plex_extras_folder_is_an_extra() {
        for (path, extra) in [
            ("/movies/Heat (1995)/Extras/Making of.mkv", true),
            ("/movies/Heat (1995)/behind the scenes/Robbery.mkv", true),
            ("/movies/Heat (1995)/Trailers/Heat.mkv", true),
            ("/movies/Heat (1995)/Heat.mkv", false),
            ("/movies/Extras (2009)/Extras.mkv", false),
            ("/tv/Show/Season 01/Show - S01E01.mkv", false),
        ] {
            assert_eq!(extra, is_extra(Path::new(path)), "{path}");
        }
    }

    #[test]
    fn an_episode_is_weighed_by_the_files_that_back_it_alone() {
        let order = [
            QualityTier::WebDl2160p,
            QualityTier::BluRay1080p,
            QualityTier::WebDl1080p,
        ];
        let profile = QualityProfile {
            name: "4K".to_owned(),
            media_type: MediaType::Tv,
            allowed: order.iter().copied().collect(),
            preferred_order: order.to_vec(),
            upgrade_allowed: true,
            cutoff: QualityTier::WebDl2160p,
            language: ProfileLanguage::Any,
        };
        let held = |id, name: &str, quality, episodes: &[i64]| HeldEpisodeFile {
            file: EpisodeFile {
                id,
                path: format!("/data/tv/Show/Season 01/{name}"),
                size_bytes: 1,
                quality,
                parsed: None,
                imported_at: at(1),
                grab_id: None,
            },
            episodes: episodes.iter().copied().collect(),
        };
        let files = [
            held(
                1,
                "Show - S01E01-E02 - WEBDL-1080p.mkv",
                Some(QualityTier::WebDl1080p),
                &[1, 2],
            ),
            held(
                2,
                "Show - S01E02 - WEBDL-2160p.mkv",
                Some(QualityTier::WebDl2160p),
                &[2],
            ),
            held(3, "Show - S01E03.mkv", None, &[3]),
        ];

        assert_eq!(
            [
                Some(
                    profile
                        .better_copy(QualityTier::WebDl1080p)
                        .expect("a 4K copy is better than WEB-DL 1080p")
                ),
                None,
                None,
                None,
            ],
            [1, 2, 3, 4].map(|episode| episode_better_copy(&profile, &files, episode)),
            "E1 may take a copy better than the shared 1080p file; E2 holds its own 4K file at \
             the cutoff; E3's file is of no tier the profile ranks; E4 holds nothing",
        );
    }
}
