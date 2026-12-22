//! Which movies, episodes, seasons and albums are at their quality profile's
//! cutoff.
//!
//! One rule answers every question cider asks: the import loops ask it about
//! what a grab just landed, the operator's "Unmonitor what already meets its cutoff"
//! asks it about the whole library, so the sweep unmonitors exactly what the
//! imports would have, and the title pages ask it about what cider stopped
//! watching, so they say "best quality reached" only while it is true. The rule
//! on a set of files is [`QualityProfile::best_meets_cutoff`]; this repo reads
//! what it is applied to. Reads only: the flips are
//! [`ActivityEventRepo`]'s.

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

    /// Those of `ids`, subjects of `kind`, cider unmonitored on its own whose
    /// files meet their quality profile's cutoff as it stands now: a movie's
    /// or an episode's best file, a file of every episode of a season, of every
    /// wanted track of an album. A subject monitored again since cider
    /// unmonitored it is left out.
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
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::collections::{BTreeSet, HashSet};

    use cider_core::{
        MediaType, ProfileLanguage, QualityProfile, QualityTier, ReleaseType, SeriesStatus, TvdbId,
    };

    use crate::error::StorageError;
    use crate::repo::episode::NewEpisode;
    use crate::repo::quality_profile::NewQualityProfile;
    use crate::repo::root_folder::NewRootFolder;
    use crate::repo::season::NewSeason;
    use crate::repo::series::NewSeries;
    use crate::repo::{
        ActivitySubject, ActivitySubjectKind, AutoUnmonitorReason, NewAlbum, NewTrack,
        QualityProfileUpdate,
    };
    use crate::storage::Storage;
    use crate::test_util::{self, Placement, TestStorage, at, storage};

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

    const SEEDED_METADATA_PROFILE: i64 = 1;

    async fn placed(storage: &Storage, media_type: MediaType, cutoff: QualityTier) -> Placement {
        let order: &[QualityTier] = match media_type {
            MediaType::Movies | MediaType::Tv => &[
                QualityTier::WebDl2160p,
                QualityTier::WebDl1080p,
                QualityTier::WebDl720p,
            ],
            MediaType::Music => &[QualityTier::Flac, QualityTier::Mp3_320],
        };
        Placement::seed(
            storage,
            "/library",
            test_util::quality_profile("Cutoff", media_type, order, cutoff),
        )
        .await
    }

    // A movie holding a copy at its cutoff of 1080p, unmonitored by cider.
    async fn finished_movie(storage: &Storage, placement: Placement) -> i64 {
        let movie_id = storage
            .movies()
            .create(&test_util::new_movie(550, "Fight Club", placement))
            .await
            .expect("movie")
            .id;
        storage
            .movie_files()
            .insert(&test_util::movie_file(
                movie_id,
                "/library/fight-club.mkv".to_owned(),
                1,
                QualityTier::WebDl1080p,
                at(400),
            ))
            .await
            .expect("movie file");
        stop_watching(storage, ActivitySubject::Movie(movie_id)).await;
        movie_id
    }

    async fn stop_watching(storage: &Storage, subject: ActivitySubject) {
        let flipped = storage
            .activity_events()
            .auto_unmonitor(subject, AutoUnmonitorReason::CutoffReached, at(500))
            .await
            .expect("auto-unmonitor");
        assert!(flipped, "the subject was monitored");
    }

    async fn reached(storage: &Storage, subject: ActivitySubject) -> bool {
        storage
            .cutoff()
            .best_quality_reached(subject.kind(), &[subject.id()])
            .await
            .expect("best quality read")
            == HashSet::from([subject.id()])
    }

    #[tokio::test]
    async fn a_movie_cider_stopped_watching_at_its_cutoff_has_its_best_quality() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let placement = placed(&storage, MediaType::Movies, QualityTier::WebDl1080p).await;
        let stopped = finished_movie(&storage, placement).await;
        let by_hand = storage
            .movies()
            .create(&test_util::new_movie(603, "The Matrix", placement))
            .await
            .expect("movie")
            .id;
        storage
            .movie_files()
            .insert(&test_util::movie_file(
                by_hand,
                "/library/the-matrix.mkv".to_owned(),
                1,
                QualityTier::WebDl1080p,
                at(400),
            ))
            .await
            .expect("movie file");
        storage
            .movies()
            .set_monitored(by_hand, false)
            .await
            .expect("unmonitor by hand");

        let reached = storage
            .cutoff()
            .best_quality_reached(ActivitySubjectKind::Movie, &[stopped, by_hand])
            .await
            .expect("best quality read");

        assert_eq!(
            HashSet::from([stopped]),
            reached,
            "a movie unmonitored by hand is left out though its copy is as good",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_movie_whose_copy_was_replaced_by_a_worse_one_is_not_at_its_best() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let placement = placed(&storage, MediaType::Movies, QualityTier::WebDl1080p).await;
        let movie_id = finished_movie(&storage, placement).await;

        hold_only(&storage, "movie_files", QualityTier::WebDl720p).await;

        assert!(!reached(&storage, ActivitySubject::Movie(movie_id)).await);
        storage.close().await;
    }

    #[tokio::test]
    async fn a_cutoff_raised_after_cider_stopped_watching_a_movie_is_not_reached() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let placement = placed(&storage, MediaType::Movies, QualityTier::WebDl1080p).await;
        let movie_id = finished_movie(&storage, placement).await;
        let profiles = storage.quality_profiles();
        let stored = profiles
            .by_id(placement.quality_profile_id)
            .await
            .expect("read profile")
            .expect("profile row")
            .profile;

        profiles
            .update(
                placement.quality_profile_id,
                &QualityProfileUpdate {
                    profile: QualityProfile {
                        cutoff: QualityTier::WebDl2160p,
                        ..stored
                    },
                },
            )
            .await
            .expect("raise the cutoff");

        assert!(!reached(&storage, ActivitySubject::Movie(movie_id)).await);
        storage.close().await;
    }

    #[tokio::test]
    async fn a_season_is_at_its_best_while_every_episode_of_it_is() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let SeededEpisode {
            series_id,
            episode_id,
        } = one_episode_series(&storage).await;
        let season_id = storage
            .seasons()
            .by_series(series_id)
            .await
            .expect("seasons")[0]
            .id;
        let file = storage
            .episode_files()
            .create(&test_util::episode_file(
                "/library/s01e01.mkv".to_owned(),
                1,
                Some(QualityTier::WebDl1080p),
                None,
                at(400),
            ))
            .await
            .expect("episode file");
        storage
            .episode_files()
            .attach(file.id, &[episode_id])
            .await
            .expect("attach");
        let subjects = [
            ActivitySubject::Season(season_id),
            ActivitySubject::Episode(episode_id),
        ];
        for subject in subjects {
            stop_watching(&storage, subject).await;
        }
        let both = async || {
            [
                reached(&storage, subjects[0]).await,
                reached(&storage, subjects[1]).await,
            ]
        };

        let alone = both().await;
        storage
            .episodes()
            .create(&NewEpisode {
                series_id,
                season_id,
                number: 2,
                absolute_number: None,
                title: None,
                aired_at: Some(at(600)),
                monitored: false,
            })
            .await
            .expect("an episode with no file");
        let beside_a_missing_one = both().await;
        hold_only(&storage, "episode_files", QualityTier::WebDl720p).await;
        let worse = both().await;

        assert_eq!(
            [[true, true], [false, true], [false, false]],
            [alone, beside_a_missing_one, worse],
            "the season, then the episode",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_album_is_at_its_best_while_every_wanted_track_is() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let placement = placed(&storage, MediaType::Music, QualityTier::Flac).await;
        let artist = storage
            .artists()
            .create(&test_util::new_artist(
                "Pink Floyd",
                placement,
                SEEDED_METADATA_PROFILE,
            ))
            .await
            .expect("artist")
            .id;
        let album = storage
            .albums()
            .create(&NewAlbum {
                artist_id: artist,
                mb_id: None,
                title: "Animals".to_owned(),
                release_type: ReleaseType::Album,
                released_at: None,
                monitored: true,
            })
            .await
            .expect("album")
            .id;
        let track = storage
            .tracks()
            .create(&NewTrack {
                album_id: album,
                mb_id: None,
                disc_number: 1,
                track_number: 1,
                title: "Pigs on the Wing".to_owned(),
                duration_ms: None,
            })
            .await
            .expect("track")
            .id;
        storage
            .track_files()
            .insert(&test_util::track_file(
                track,
                "/library/pigs.flac".to_owned(),
                1,
                Some(QualityTier::Flac),
                None,
                at(400),
            ))
            .await
            .expect("track file");
        let subject = ActivitySubject::Album(album);
        stop_watching(&storage, subject).await;

        let lossless = reached(&storage, subject).await;
        hold_only(&storage, "track_files", QualityTier::Mp3_320).await;

        assert_eq!([true, false], [lossless, reached(&storage, subject).await]);
        storage.close().await;
    }

    async fn hold_only(storage: &Storage, table: &'static str, tier: QualityTier) {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE {table} SET quality = ?1"
        )))
        .bind(tier.as_str())
        .execute(storage.pool().write())
        .await
        .expect("replace every held copy");
    }
}
