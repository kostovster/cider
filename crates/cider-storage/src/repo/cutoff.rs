//! Which monitored movies, episodes, seasons and albums are at their quality
//! profile's cutoff.
//!
//! One rule answers both questions cider asks: the import loops ask it about
//! what a grab just landed, and the operator's "Unmonitor what already meets its cutoff"
//! asks it about the whole library, so the sweep unmonitors exactly what the
//! imports would have. The rule on a set of files is
//! [`QualityProfile::best_meets_cutoff`]; this repo reads what it is applied
//! to. Reads only: the flips are [`ActivityEventRepo`](super::ActivityEventRepo)'s.

use std::collections::BTreeSet;

use cider_core::{Album, Episode, Movie, QualityProfile, SeriesStatus};

use crate::error::StorageError;
use crate::pool::Pool;

use super::{
    ActivitySubject, AlbumRepo, ArtistRepo, EpisodeFileRepo, EpisodeRepo, MovieFileRepo, MovieRepo,
    QualityProfileRepo, SeasonRepo, SeriesRepo, TrackFileRepo, TrackRepo,
};

/// Reads which monitored items are at their quality profile's cutoff. Holds no
/// secret.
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
            Some(tracked) => self.movie_at_cutoff(&tracked.movie).await,
            None => Ok(false),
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
            Some(album) => self.album_at_cutoff(&album).await,
            None => Ok(false),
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
            if self.album_at_cutoff(&listed.album).await? {
                at_cutoff.push(ActivitySubject::Album(listed.album.id));
            }
        }
        Ok(at_cutoff)
    }

    async fn movie_at_cutoff(&self, movie: &Movie) -> Result<bool, StorageError> {
        if !movie.monitored {
            return Ok(false);
        }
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
        if !album.monitored {
            return Ok(false);
        }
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

    async fn profile(&self, id: i64) -> Result<Option<QualityProfile>, StorageError> {
        QualityProfileRepo::new(self.pool)
            .by_id(id)
            .await
            .map(|record| record.map(|record| record.profile))
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::collections::BTreeSet;

    use cider_core::{
        MediaType, ProfileLanguage, QualityProfile, QualityTier, SeriesStatus, TvdbId,
    };

    use crate::error::StorageError;
    use crate::repo::episode::NewEpisode;
    use crate::repo::quality_profile::NewQualityProfile;
    use crate::repo::root_folder::NewRootFolder;
    use crate::repo::season::NewSeason;
    use crate::repo::series::NewSeries;
    use crate::storage::Storage;
    use crate::test_util::{self, TestStorage, at, storage};

    struct SeededEpisode {
        series_id: i64,
        episode_id: i64,
    }

    async fn one_episode_series(storage: &Storage) -> SeededEpisode {
        let root = storage
            .root_folders()
            .create(&NewRootFolder {
                path: "/data/tv".to_owned(),
                media_type: MediaType::Tv,
                created_at: at(1),
            })
            .await
            .expect("root");
        let profile = storage
            .quality_profiles()
            .create(&NewQualityProfile {
                profile: QualityProfile {
                    name: "Test".to_owned(),
                    media_type: MediaType::Tv,
                    allowed: BTreeSet::from([QualityTier::WebDl1080p]),
                    preferred_order: vec![QualityTier::WebDl1080p],
                    upgrade_allowed: true,
                    cutoff: QualityTier::WebDl1080p,
                    language: ProfileLanguage::Any,
                },
                created_at: at(1),
            })
            .await
            .expect("profile");
        let series = storage
            .series()
            .create(&NewSeries {
                tvdb_id: TvdbId::try_from(1_u32).expect("tvdb"),
                tmdb_id: None,
                imdb_id: None,
                title: "Series".to_owned(),
                original_title: None,
                original_language: None,
                year: Some(2008),
                status: SeriesStatus::Continuing,
                overview: None,
                network: None,
                poster_url: None,
                backdrop_url: None,
                quality_profile_id: profile.id,
                root_folder_id: root.id,
                path: None,
                added_at: at(1),
            })
            .await
            .expect("series");
        let season = storage
            .seasons()
            .create(&NewSeason {
                series_id: series.id,
                number: 1,
                monitored: true,
            })
            .await
            .expect("season");
        let episode = storage
            .episodes()
            .create(&NewEpisode {
                series_id: series.id,
                season_id: season.id,
                number: 1,
                absolute_number: Some(1),
                title: None,
                aired_at: Some(at(100)),
                monitored: true,
            })
            .await
            .expect("episode");
        SeededEpisode {
            series_id: series.id,
            episode_id: episode.id,
        }
    }

    #[tokio::test]
    async fn the_cutoff_of_an_episode_whose_file_stores_an_unknown_quality_fails() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let SeededEpisode {
            series_id,
            episode_id,
        } = one_episode_series(&storage).await;
        let files = storage.episode_files();
        let file = files
            .create(&test_util::episode_file(
                "/data/tv/s01e01.mkv".to_owned(),
                1,
                Some(QualityTier::WebDl1080p),
                None,
                at(1_000),
            ))
            .await
            .expect("create");
        files.attach(file.id, &[episode_id]).await.expect("attach");
        sqlx::query("UPDATE episode_files SET quality = 'WebDL1080' WHERE id = ?1")
            .bind(file.id)
            .execute(storage.pool().write())
            .await
            .expect("raw write");

        let read = storage.cutoff().series(series_id, &[episode_id]).await;

        assert!(
            matches!(read, Err(StorageError::MalformedData(_))),
            "an unknown stored quality fails the cutoff read, got {read:?}",
        );
    }
}
