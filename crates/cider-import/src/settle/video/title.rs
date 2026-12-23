//! What the settle of a video asks of the title it settles for, a movie or a
//! series' episodes: its scheme's path, the record of a change and the outcome.

use std::collections::BTreeSet;
use std::future::Future;
use std::path::{Path, PathBuf};

use cider_core::{EpisodeFile, Movie, MovieFile, QualityTier, Series};
use cider_storage::{
    CopySettled, EpisodeCopyChange, EpisodeRelocation, MovieCopyChange, MovieRelocation,
    NewEpisodeFile, NewEpisodeImport, NewMovieFile, SettledEpisodeCopy, SettledMovieCopy, Storage,
};
use jiff::Timestamp;

use crate::error::ImportError;
use crate::held::VideoRow;
use crate::pipeline::ImportOutcome;
use crate::tv::TvImportOutcome;
use crate::{landing, naming, place};

use super::EpisodeClaim;
use super::disk::Disk;

pub trait Title: Sync {
    type Row: VideoRow;
    type Claim: Sync;
    type Outcome: Send;

    // The scheme's path for `source` in the title's folder; `None` when the
    // title has no folder or the path is too long.
    fn destination(
        &self,
        disk: &Disk,
        claim: &Self::Claim,
        source: &Path,
        tier: QualityTier,
    ) -> impl Future<Output = Result<Option<PathBuf>, ImportError>> + Send;
    fn record(
        &self,
        claim: &Self::Claim,
        change: Change<'_, Self::Row>,
        settled: &[CopySettled],
        at: Timestamp,
    ) -> impl Future<Output = Result<bool, ImportError>> + Send;
    fn stored(&self, path: &str) -> impl Future<Output = Result<Self::Row, ImportError>> + Send;
    fn removed(source: String, kept: String) -> Self::Outcome;
    fn unsettled(source: String) -> Self::Outcome;
    fn landed(claim: &Self::Claim, row: Self::Row, replaced: Option<&Self::Row>) -> Self::Outcome;
}

pub struct MovieTitle<'a> {
    pub storage: &'a Storage,
    pub movie: &'a Movie,
}

impl Title for MovieTitle<'_> {
    type Row = MovieFile;
    type Claim = ();
    type Outcome = ImportOutcome;

    async fn destination(
        &self,
        disk: &Disk,
        _claim: &Self::Claim,
        source: &Path,
        tier: QualityTier,
    ) -> Result<Option<PathBuf>, ImportError> {
        let Some(home) = &disk.home else {
            return Ok(None);
        };
        let scheme = naming::destination_path(
            home.path(),
            &self.movie.title,
            self.movie.year,
            tier,
            &landing::extension_lossy(source),
        );
        Ok(disk.destination(&scheme, &[]))
    }

    async fn record(
        &self,
        _claim: &Self::Claim,
        change: Change<'_, MovieFile>,
        settled: &[CopySettled],
        at: Timestamp,
    ) -> Result<bool, ImportError> {
        let row = |landing: &Landing| NewMovieFile {
            movie_id: self.movie.id,
            path: landing.path.clone(),
            size_bytes: landing.size_bytes,
            quality: landing.tier,
            added_at: at,
            grab_id: None,
        };
        let relocations: Vec<MovieRelocation>;
        let landed: NewMovieFile;
        let change = match change {
            Change::Relocated(moved) => {
                relocations = moved
                    .iter()
                    .map(|relocation| MovieRelocation {
                        file: relocation.row.clone(),
                        path: relocation.path.clone(),
                        size_bytes: relocation.size_bytes,
                        quality: relocation.tier,
                    })
                    .collect();
                MovieCopyChange::Relocated(&relocations)
            }
            Change::Replaced { landing, replaced } => {
                landed = row(landing);
                MovieCopyChange::Replaced {
                    landed: &landed,
                    replaced,
                }
            }
            Change::Kept(landing) => {
                landed = row(landing);
                MovieCopyChange::Kept(&landed)
            }
        };
        let unit = SettledMovieCopy {
            movie_id: self.movie.id,
            change,
            settled,
            at,
        };
        self.storage
            .movie_files()
            .record_settled(&unit)
            .await
            .map_err(ImportError::from)
    }

    async fn stored(&self, path: &str) -> Result<MovieFile, ImportError> {
        self.storage
            .movie_files()
            .by_path(path)
            .await?
            .ok_or_else(|| ImportError::InvalidReference {
                kind: "movie_file",
                detail: format!("the settled movie file {path} reads back no row"),
            })
    }

    fn removed(source: String, kept: String) -> ImportOutcome {
        ImportOutcome::RemovedAsCopy { source, kept }
    }

    fn unsettled(source: String) -> ImportOutcome {
        ImportOutcome::Unsettled { source }
    }

    fn landed(_claim: &(), file: MovieFile, replaced: Option<&MovieFile>) -> ImportOutcome {
        match replaced {
            Some(replaced) => ImportOutcome::Upgraded {
                file,
                previous_quality: replaced.quality,
            },
            None => ImportOutcome::Imported { file },
        }
    }
}

pub struct EpisodeKey {
    season: u16,
    numbers: Vec<u16>,
    episode_ids: Vec<i64>,
    episode_title: Option<String>,
}

impl EpisodeKey {
    pub fn of(claim: &EpisodeClaim<'_>) -> Self {
        Self {
            season: claim.season,
            numbers: claim.numbers.to_vec(),
            episode_ids: claim.episode_ids.to_vec(),
            episode_title: claim.episode_title.map(str::to_owned),
        }
    }
}

pub struct EpisodeTitle<'a> {
    pub storage: &'a Storage,
    pub series: &'a Series,
}

impl Title for EpisodeTitle<'_> {
    type Row = EpisodeFile;
    type Claim = EpisodeKey;
    type Outcome = TvImportOutcome;

    async fn destination(
        &self,
        disk: &Disk,
        claim: &Self::Claim,
        source: &Path,
        tier: QualityTier,
    ) -> Result<Option<PathBuf>, ImportError> {
        let Some(home) = &disk.home else {
            return Ok(None);
        };
        let scheme = naming::episode_destination_path(
            home.path(),
            &self.series.title,
            claim.season,
            &claim.numbers,
            claim.episode_title.as_deref(),
            tier,
            &landing::extension_lossy(source),
        );
        let siblings = place::season_files(self.storage, self.series.id, claim.season).await?;
        Ok(disk.destination(&scheme, &siblings))
    }

    async fn record(
        &self,
        claim: &Self::Claim,
        change: Change<'_, EpisodeFile>,
        settled: &[CopySettled],
        at: Timestamp,
    ) -> Result<bool, ImportError> {
        let replaced_ids: BTreeSet<i64> = claim.episode_ids.iter().copied().collect();
        let none = BTreeSet::new();
        let import = |landing: &Landing, upgraded_episode_ids| NewEpisodeImport {
            file: NewEpisodeFile {
                path: landing.path.clone(),
                size_bytes: landing.size_bytes,
                quality: landing.tier.is_classified().then_some(landing.tier),
                parsed: None,
                imported_at: at,
                grab_id: None,
            },
            episode_ids: &claim.episode_ids,
            upgraded_episode_ids,
            superseded: &[],
            unlinked: &[],
            monitors_landed: true,
            settled: &[],
        };
        let relocations: Vec<EpisodeRelocation>;
        let landed: NewEpisodeImport<'_>;
        let change = match change {
            Change::Relocated(moved) => {
                relocations = moved
                    .iter()
                    .map(|relocation| EpisodeRelocation {
                        file: relocation.row.clone(),
                        path: relocation.path.clone(),
                        size_bytes: relocation.size_bytes,
                        quality: relocation.tier.is_classified().then_some(relocation.tier),
                    })
                    .collect();
                EpisodeCopyChange::Relocated(&relocations)
            }
            Change::Replaced { landing, replaced } => {
                landed = import(landing, &replaced_ids);
                EpisodeCopyChange::Replaced {
                    landed: &landed,
                    replaced,
                }
            }
            Change::Kept(landing) => {
                landed = import(landing, &none);
                EpisodeCopyChange::Kept(&landed)
            }
        };
        let unit = SettledEpisodeCopy {
            change,
            episode_ids: &claim.episode_ids,
            settled,
            at,
        };
        self.storage
            .episode_files()
            .record_settled(&unit)
            .await
            .map_err(ImportError::from)
    }

    async fn stored(&self, path: &str) -> Result<EpisodeFile, ImportError> {
        self.storage
            .episode_files()
            .by_path(path)
            .await?
            .ok_or_else(|| ImportError::InvalidReference {
                kind: "episode_file",
                detail: format!("the settled episode file {path} reads back no row"),
            })
    }

    fn removed(source: String, kept: String) -> TvImportOutcome {
        TvImportOutcome::RemovedAsCopy { source, kept }
    }

    fn unsettled(source: String) -> TvImportOutcome {
        TvImportOutcome::Unsettled { source }
    }

    fn landed(
        claim: &EpisodeKey,
        file: EpisodeFile,
        replaced: Option<&EpisodeFile>,
    ) -> TvImportOutcome {
        let episode_ids = claim.episode_ids.clone();
        match replaced {
            Some(replaced) => TvImportOutcome::Upgraded {
                file,
                episode_ids,
                previous_quality: replaced.quality,
            },
            None => TvImportOutcome::Imported { file, episode_ids },
        }
    }
}

pub enum Change<'c, Row> {
    Relocated(&'c [Relocation<Row>]),
    Replaced {
        landing: &'c Landing,
        replaced: &'c Row,
    },
    Kept(&'c Landing),
}

pub struct Landing {
    pub path: String,
    pub size_bytes: u64,
    pub tier: QualityTier,
}

#[derive(Clone)]
pub struct Relocation<Row> {
    pub row: Row,
    pub path: String,
    pub size_bytes: u64,
    pub tier: QualityTier,
}
