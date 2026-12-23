//! Which movies, episodes, seasons and albums are at their quality profile's
//! cutoff.
//!
//! The rule is [`QualityProfile::best_meets_cutoff`]; this repo reads the files
//! it is applied to, and writes nothing.

use std::collections::{BTreeSet, HashSet};

use cider_core::{Album, Episode, Movie, QualityProfile, SeriesStatus};

use crate::error::StorageError;
use crate::pool::Pool;

use super::{
    ActivityEventRepo, ActivitySubject, ActivitySubjectKind, AlbumRepo, ArtistRepo,
    EpisodeFileRepo, EpisodeRepo, MovieFileRepo, MovieRepo, QualityProfileRepo, SeasonRepo,
    SeriesRepo, TrackFileRepo, TrackRepo,
};

/// Reads which items are at their quality profile's cutoff. Holds no secret.
pub struct CutoffRepo<'pool> {
    pool: &'pool Pool,
}

impl<'pool> CutoffRepo<'pool> {
    #[must_use]
    pub const fn new(pool: &'pool Pool) -> Self {
        Self { pool }
    }

    /// Whether movie `movie_id` is monitored and its best file meets its
    /// quality profile's cutoff; `false` for an id of no row.
    ///
    /// # Errors
    /// [`StorageError::Json`] / [`StorageError::MalformedData`] on a decode
    /// failure, or [`StorageError::Query`] on a query failure.
    pub async fn movie(&self, movie_id: i64) -> Result<bool, StorageError> {
        match MovieRepo::new(self.pool).by_id(movie_id).await? {
            Some(tracked) if tracked.movie.monitored => self.movie_at_cutoff(&tracked.movie).await,
            Some(_) | None => Ok(false),
        }
    }

    /// The subjects of series `series_id` at its quality profile's cutoff among
    /// `episode_ids`: each monitored episode whose best file meets the cutoff,
    /// then, when the series has ended, each monitored season of those
    /// episodes whose every episode does. A continuing or upcoming series
    /// keeps its season flags, which its new episodes take. An id of another
    /// series is ignored; an id of no series answers nothing.
    ///
    /// # Errors
    /// [`StorageError::Json`] / [`StorageError::MalformedData`] on a decode
    /// failure, or [`StorageError::Query`] on a query failure.
    pub async fn series(
        &self,
        series_id: i64,
        episode_ids: &[i64],
    ) -> Result<Vec<ActivitySubject>, StorageError> {
        let Some(series) = SeriesRepo::new(self.pool).by_id(series_id).await? else {
            return Ok(Vec::new());
        };
        let Some(profile) = self.profile(series.quality_profile_id).await? else {
            return Ok(Vec::new());
        };
        let episodes = EpisodeRepo::new(self.pool).by_series(series_id).await?;
        let mut at_cutoff = Vec::new();
        let mut seasons = BTreeSet::new();
        for episode in episodes
            .iter()
            .filter(|episode| episode_ids.contains(&episode.id))
        {
            seasons.insert(episode.season_id);
            if episode.monitored && self.episode_at_cutoff(&profile, episode.id).await? {
                at_cutoff.push(ActivitySubject::Episode(episode.id));
            }
        }
        if matches!(series.status, SeriesStatus::Ended) {
            for season in SeasonRepo::new(self.pool).by_series(series_id).await? {
                if season.monitored
                    && seasons.contains(&season.id)
                    && self
                        .season_at_cutoff(&profile, &episodes, season.id)
                        .await?
                {
                    at_cutoff.push(ActivitySubject::Season(season.id));
                }
            }
        }
        Ok(at_cutoff)
    }

    /// Whether album `album_id` is monitored and every wanted track has a file
    /// meeting the artist's quality profile's cutoff; `false` for an album
    /// with no wanted track, a track without a file, a file of unknown quality,
    /// or an id of no row.
    ///
    /// # Errors
    /// [`StorageError::Json`] / [`StorageError::MalformedData`] on a decode
    /// failure, or [`StorageError::Query`] on a query failure.
    pub async fn album(&self, album_id: i64) -> Result<bool, StorageError> {
        match AlbumRepo::new(self.pool).by_id(album_id).await? {
            Some(album) if album.monitored => self.album_at_cutoff(&album).await,
            Some(_) | None => Ok(false),
        }
    }

    /// Those of `ids`, subjects of `kind`, cider unmonitored on its own, and
    /// nobody monitored since, whose files meet their quality profile's cutoff as
    /// it stands now, a season's by every episode and an album's by every wanted
    /// track.
    ///
    /// # Errors
    /// [`StorageError::Json`] / [`StorageError::MalformedData`] on a decode
    /// failure, or [`StorageError::Query`] on a query failure.
    pub async fn best_quality_reached(
        &self,
        kind: ActivitySubjectKind,
        ids: &[i64],
    ) -> Result<HashSet<i64>, StorageError> {
        let mut reached = HashSet::new();
        for id in ActivityEventRepo::new(self.pool)
            .auto_unmonitored(kind, ids)
            .await?
        {
            if self.subject_at_cutoff(kind.subject(id)).await? {
                reached.insert(id);
            }
        }
        Ok(reached)
    }

    async fn subject_at_cutoff(&self, subject: ActivitySubject) -> Result<bool, StorageError> {
        match subject {
            ActivitySubject::Movie(id) => match MovieRepo::new(self.pool).by_id(id).await? {
                Some(tracked) => self.movie_at_cutoff(&tracked.movie).await,
                None => Ok(false),
            },
            ActivitySubject::Episode(id) => {
                let Some(episode) = EpisodeRepo::new(self.pool).by_id(id).await? else {
                    return Ok(false);
                };
                let Some(profile) = self.series_profile(episode.series_id).await? else {
                    return Ok(false);
                };
                self.episode_at_cutoff(&profile, id).await
            }
            ActivitySubject::Season(id) => {
                let Some(season) = SeasonRepo::new(self.pool).by_id(id).await? else {
                    return Ok(false);
                };
                let Some(profile) = self.series_profile(season.series_id).await? else {
                    return Ok(false);
                };
                let episodes = EpisodeRepo::new(self.pool)
                    .by_series(season.series_id)
                    .await?;
                self.season_at_cutoff(&profile, &episodes, id).await
            }
            ActivitySubject::Album(id) => match AlbumRepo::new(self.pool).by_id(id).await? {
                Some(album) => self.album_at_cutoff(&album).await,
                None => Ok(false),
            },
        }
    }

    /// Every monitored movie, episode, season and album at its quality
    /// profile's cutoff, by the rules above with each series' every episode
    /// asked about: what the import loops would unmonitor were each item's
    /// last import now. Movies first, then each series' episodes and seasons,
    /// then albums.
    ///
    /// # Errors
    /// [`StorageError::Json`] / [`StorageError::MalformedData`] on a decode
    /// failure, or [`StorageError::Query`] on a query failure.
    pub async fn library(&self) -> Result<Vec<ActivitySubject>, StorageError> {
        let mut at_cutoff = Vec::new();
        for movie in MovieRepo::new(self.pool).list_monitored().await? {
            if self.movie_at_cutoff(&movie).await? {
                at_cutoff.push(ActivitySubject::Movie(movie.id));
            }
        }
        for series in SeriesRepo::new(self.pool).list_monitored().await? {
            let episode_ids = EpisodeRepo::new(self.pool)
                .by_series(series.id)
                .await?
                .into_iter()
                .map(|episode| episode.id)
                .collect::<Vec<_>>();
            at_cutoff.extend(self.series(series.id, &episode_ids).await?);
        }
        for listed in AlbumRepo::new(self.pool).list_all_with_artist().await? {
            if listed.album.monitored && self.album_at_cutoff(&listed.album).await? {
                at_cutoff.push(ActivitySubject::Album(listed.album.id));
            }
        }
        Ok(at_cutoff)
    }

    async fn movie_at_cutoff(&self, movie: &Movie) -> Result<bool, StorageError> {
        let Some(profile) = self.profile(movie.quality_profile_id).await? else {
            return Ok(false);
        };
        let files = MovieFileRepo::new(self.pool).by_movie(movie.id).await?;
        Ok(profile.best_meets_cutoff(files.iter().map(|file| Some(file.quality))))
    }

    async fn season_at_cutoff(
        &self,
        profile: &QualityProfile,
        episodes: &[Episode],
        season_id: i64,
    ) -> Result<bool, StorageError> {
        let mut met = true;
        let mut season = episodes
            .iter()
            .filter(|episode| episode.season_id == season_id);
        while met && let Some(episode) = season.next() {
            met = self.episode_at_cutoff(profile, episode.id).await?;
        }
        Ok(met)
    }

    async fn episode_at_cutoff(
        &self,
        profile: &QualityProfile,
        episode_id: i64,
    ) -> Result<bool, StorageError> {
        let files = EpisodeFileRepo::new(self.pool)
            .for_episode(episode_id)
            .await?;
        Ok(profile.best_meets_cutoff(files.iter().map(|file| file.quality)))
    }

    async fn album_at_cutoff(&self, album: &Album) -> Result<bool, StorageError> {
        let Some(artist) = ArtistRepo::new(self.pool).by_id(album.artist_id).await? else {
            return Ok(false);
        };
        let Some(profile) = self.profile(artist.quality_profile_id).await? else {
            return Ok(false);
        };
        let tracks = TrackRepo::new(self.pool).wanted_by_album(album.id).await?;
        let mut met = !tracks.is_empty();
        let mut remaining = tracks.iter();
        while met && let Some(track) = remaining.next() {
            let files = TrackFileRepo::new(self.pool).by_track(track.id).await?;
            met = profile.best_meets_cutoff(files.iter().map(|file| file.quality));
        }
        Ok(met)
    }

    async fn series_profile(&self, series_id: i64) -> Result<Option<QualityProfile>, StorageError> {
        match SeriesRepo::new(self.pool).by_id(series_id).await? {
            Some(series) => self.profile(series.quality_profile_id).await,
            None => Ok(None),
        }
    }

    async fn profile(&self, id: i64) -> Result<Option<QualityProfile>, StorageError> {
        QualityProfileRepo::new(self.pool)
            .by_id(id)
            .await
            .map(|record| record.map(|record| record.profile))
    }
}

#[cfg(test)]
mod test;
