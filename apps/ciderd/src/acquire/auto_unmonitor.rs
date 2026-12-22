//! Unmonitor what a grab's import brings to its quality profile's cutoff.
//!
//! Once an item's best file meets its profile's cutoff the import gate refuses
//! every later file for it, so the item is as good as its profile
//! will make it.
//!
//! Every entry point honours the operator's `download_settings`
//! `unmonitor_at_cutoff` switch and is best-effort: a failed read or write is
//! logged at warn and leaves what it had not flipped yet monitored, never
//! failing the import tick.

use cider_storage::{ActivitySubject, AutoUnmonitorReason, Storage, StorageError};
use jiff::Timestamp;

/// Unmonitor movie `movie_id` when it is monitored and its best file meets its
/// quality profile's cutoff.
pub async fn after_movie_import(storage: &Storage, movie_id: i64, now: Timestamp) {
    if enabled(storage).await {
        log_failure(
            "movie",
            movie_id,
            unmonitor_movie(storage, movie_id, now).await,
        );
    }
}

/// Unmonitor each monitored episode of `episode_ids` in series `series_id`
/// whose best file meets the series' quality profile's cutoff. When the series
/// has ended, also unmonitor each season of those episodes whose every episode
/// is at the cutoff, so the series reads unmonitored once all of them are; a
/// continuing or upcoming series keeps its season flags, which its new episodes
/// take. An id of another series is ignored.
pub async fn after_episode_import(
    storage: &Storage,
    series_id: i64,
    episode_ids: &[i64],
    now: Timestamp,
) {
    if !episode_ids.is_empty() && enabled(storage).await {
        log_failure(
            "series",
            series_id,
            unmonitor_episodes(storage, series_id, episode_ids, now).await,
        );
    }
}

/// Unmonitor album `album_id` when it is monitored and every wanted track has
/// a file meeting the artist's quality profile's cutoff; an album with no
/// wanted track, a track without a file, or a file of unknown quality stays
/// monitored.
pub async fn after_album_import(storage: &Storage, album_id: i64, now: Timestamp) {
    if enabled(storage).await {
        log_failure(
            "album",
            album_id,
            unmonitor_album(storage, album_id, now).await,
        );
    }
}

// A read error answers `false`: nothing is unmonitored on a guess.
async fn enabled(storage: &Storage) -> bool {
    match storage.download_settings().get().await {
        Ok(settings) => settings.unmonitor_at_cutoff,
        Err(err) => {
            tracing::warn!(
                error = %err,
                "import loop could not read download_settings; unmonitoring nothing this import",
            );
            false
        }
    }
}

fn log_failure(kind: &'static str, id: i64, outcome: Result<(), StorageError>) {
    if let Err(err) = outcome {
        tracing::warn!(
            kind,
            id,
            error = %err,
            "import loop could not unmonitor what reached its quality cutoff; it stays monitored",
        );
    }
}

async fn unmonitor_movie(
    storage: &Storage,
    movie_id: i64,
    now: Timestamp,
) -> Result<(), StorageError> {
    if storage.cutoff().movie(movie_id).await?
        && unmonitor_with_event(storage, ActivitySubject::Movie(movie_id), now).await?
    {
        tracing::info!(
            movie_id,
            "unmonitored a movie its import brought to its quality cutoff"
        );
    }
    Ok(())
}

async fn unmonitor_episodes(
    storage: &Storage,
    series_id: i64,
    episode_ids: &[i64],
    now: Timestamp,
) -> Result<(), StorageError> {
    for subject in storage.cutoff().series(series_id, episode_ids).await? {
        if unmonitor_with_event(storage, subject, now).await? {
            tracing::info!(
                series_id,
                ?subject,
                "unmonitored an episode, or a season of an ended series, its import brought to its quality cutoff"
            );
        }
    }
    Ok(())
}

async fn unmonitor_album(
    storage: &Storage,
    album_id: i64,
    now: Timestamp,
) -> Result<(), StorageError> {
    if storage.cutoff().album(album_id).await?
        && unmonitor_with_event(storage, ActivitySubject::Album(album_id), now).await?
    {
        tracing::info!(
            album_id,
            "unmonitored an album its import brought to its quality cutoff"
        );
    }
    Ok(())
}

async fn unmonitor_with_event(
    storage: &Storage,
    subject: ActivitySubject,
    now: Timestamp,
) -> Result<bool, StorageError> {
    storage
        .activity_events()
        .auto_unmonitor(subject, AutoUnmonitorReason::CutoffReached, now)
        .await
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use std::collections::BTreeSet;

    use cider_core::{
        MediaType, ProfileLanguage, QualityProfile, QualityTier, ReleaseType, SeriesStatus,
    };
    use cider_storage::test_util::{
        self, Placement, TestStorage, at, episode_file, movie_file, storage, track_file,
    };
    use cider_storage::{
        ActivitySubject, DownloadSettingsUpdate, NewAlbum, NewEpisode, NewMovie, NewSeason,
        NewSeasonWithEpisodes, NewSeries, NewTrack, QualityProfileUpdate, Storage,
    };
    use cider_test_support::activity_events::{StoredActivityEvent, activity_events as events};

    use super::{after_album_import, after_episode_import, after_movie_import};

    // The metadata profile migration 0001 seeds for music.
    const SEEDED_METADATA_PROFILE: i64 = 1;

    const IMPORTED_AT: i64 = 4_000;

    fn unmonitored_at_import() -> StoredActivityEvent {
        StoredActivityEvent {
            at: IMPORTED_AT,
            kind: "auto_unmonitored".to_owned(),
            reason: "cutoff_reached".to_owned(),
        }
    }

    async fn switch(storage: &Storage, on: bool) {
        storage
            .download_settings()
            .put(
                &DownloadSettingsUpdate {
                    unmonitor_at_cutoff: on,
                },
                1,
            )
            .await
            .expect("store the switch");
    }

    // A root folder and a quality profile for `media_type`.
    async fn placement(
        storage: &Storage,
        media_type: MediaType,
        preferred_order: &[QualityTier],
        cutoff: QualityTier,
    ) -> Placement {
        Placement::seed(
            storage,
            &format!("/library/{}", media_type.as_str()),
            test_util::quality_profile(
                &format!("{} profile", media_type.as_str()),
                media_type,
                preferred_order,
                cutoff,
            ),
        )
        .await
    }

    async fn movie_with_file(storage: &Storage, quality: QualityTier) -> i64 {
        let placement = placement(
            storage,
            MediaType::Movies,
            &[QualityTier::WebDl1080p, QualityTier::WebDl720p],
            QualityTier::WebDl1080p,
        )
        .await;
        let movie_id = storage
            .movies()
            .create(&NewMovie {
                year: Some(1999),
                runtime_minutes: Some(136),
                digital_release_at: Some(at(1_000)),
                added_at: at(2_000),
                ..test_util::new_movie(603, "The Matrix", placement)
            })
            .await
            .expect("movie")
            .id;
        storage
            .movie_files()
            .insert(&movie_file(
                movie_id,
                "/library/movies/The Matrix (1999).mkv".to_owned(),
                1,
                quality,
                at(3_000),
            ))
            .await
            .expect("movie file");
        movie_id
    }

    async fn movie_monitored(storage: &Storage, movie_id: i64) -> bool {
        storage
            .movies()
            .by_id(movie_id)
            .await
            .expect("read movie")
            .expect("movie row")
            .movie
            .monitored
    }

    // Returns `(series_id, season_id, episode_ids)`.
    async fn series_with_files(
        storage: &Storage,
        status: SeriesStatus,
        files: &[Option<QualityTier>],
    ) -> (i64, i64, Vec<i64>) {
        let placement = placement(
            storage,
            MediaType::Tv,
            &[QualityTier::WebDl1080p, QualityTier::WebDl720p],
            QualityTier::WebDl1080p,
        )
        .await;
        let series = storage
            .series()
            .create(&NewSeries {
                year: Some(2008),
                status,
                ..test_util::new_series(81_189, "Breaking Bad", placement)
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
        let mut episode_ids = Vec::new();
        for (number, quality) in (1_u16..).zip(files) {
            let episode = storage
                .episodes()
                .create(&NewEpisode {
                    series_id: series.id,
                    season_id: season.id,
                    number,
                    absolute_number: Some(number),
                    title: None,
                    aired_at: Some(at(100)),
                    monitored: true,
                })
                .await
                .expect("episode");
            let file = storage
                .episode_files()
                .create(&episode_file(
                    format!("/library/tv/Breaking Bad/S01E{number:02}.mkv"),
                    1,
                    *quality,
                    None,
                    at(300),
                ))
                .await
                .expect("episode file");
            storage
                .episode_files()
                .attach(file.id, &[episode.id])
                .await
                .expect("attach episode file");
            episode_ids.push(episode.id);
        }
        (series.id, season.id, episode_ids)
    }

    async fn episodes_monitored(storage: &Storage, series_id: i64) -> Vec<bool> {
        storage
            .episodes()
            .by_series(series_id)
            .await
            .expect("read episodes")
            .into_iter()
            .map(|episode| episode.monitored)
            .collect()
    }

    async fn season_monitored(storage: &Storage, season_id: i64) -> bool {
        storage
            .seasons()
            .by_id(season_id)
            .await
            .expect("read season")
            .expect("season row")
            .monitored
    }

    async fn series_monitored(storage: &Storage, series_id: i64) -> bool {
        storage
            .series()
            .by_id(series_id)
            .await
            .expect("read series")
            .expect("series row")
            .monitored
    }

    #[derive(Clone, Copy)]
    enum Held {
        Nothing,
        // One file of this quality, `None` when unclassified.
        File(Option<QualityTier>),
    }

    async fn album_with_files(storage: &Storage, files: &[Held]) -> i64 {
        let placement = placement(
            storage,
            MediaType::Music,
            &[QualityTier::Flac, QualityTier::Mp3_320],
            QualityTier::Flac,
        )
        .await;
        let artist = storage
            .artists()
            .create(&test_util::new_artist(
                "Radiohead",
                placement,
                SEEDED_METADATA_PROFILE,
            ))
            .await
            .expect("artist");
        let album = storage
            .albums()
            .create(&NewAlbum {
                artist_id: artist.id,
                mb_id: None,
                title: "OK Computer".to_owned(),
                release_type: ReleaseType::Album,
                released_at: None,
                monitored: true,
            })
            .await
            .expect("album");
        for (number, file) in (1_u16..).zip(files) {
            let track = storage
                .tracks()
                .create(&NewTrack {
                    album_id: album.id,
                    mb_id: None,
                    disc_number: 1,
                    track_number: number,
                    title: format!("Track {number}"),
                    duration_ms: None,
                })
                .await
                .expect("track");
            if let Held::File(quality) = file {
                storage
                    .track_files()
                    .insert(&track_file(
                        track.id,
                        format!("/library/music/OK Computer/{number:02}.flac"),
                        1,
                        *quality,
                        None,
                        at(300),
                    ))
                    .await
                    .expect("track file");
            }
        }
        album.id
    }

    async fn album_monitored(storage: &Storage, album_id: i64) -> bool {
        storage
            .albums()
            .by_id(album_id)
            .await
            .expect("read album")
            .expect("album row")
            .monitored
    }

    #[tokio::test]
    async fn a_movie_whose_file_meets_its_cutoff_is_unmonitored() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = movie_with_file(&storage, QualityTier::WebDl1080p).await;

        after_movie_import(&storage, movie_id, at(IMPORTED_AT)).await;

        assert_eq!(
            (false, vec![unmonitored_at_import()]),
            (
                movie_monitored(&storage, movie_id).await,
                events(&storage, ActivitySubject::Movie(movie_id)).await,
            ),
            "a movie at its cutoff is as good as its profile makes it, and the flip is \
             recorded once",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_second_import_of_an_unmonitored_movie_records_no_second_event() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = movie_with_file(&storage, QualityTier::WebDl1080p).await;

        after_movie_import(&storage, movie_id, at(IMPORTED_AT)).await;
        after_movie_import(&storage, movie_id, at(IMPORTED_AT + 60)).await;

        assert_eq!(
            vec![unmonitored_at_import()],
            events(&storage, ActivitySubject::Movie(movie_id)).await,
            "only a flip is recorded; the movie was already unmonitored the second time",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_movie_below_its_cutoff_stays_monitored() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = movie_with_file(&storage, QualityTier::WebDl720p).await;

        after_movie_import(&storage, movie_id, at(IMPORTED_AT)).await;

        assert_eq!(
            (true, Vec::new()),
            (
                movie_monitored(&storage, movie_id).await,
                events(&storage, ActivitySubject::Movie(movie_id)).await,
            ),
            "a 720p file under a 1080p cutoff leaves the movie monitored and records nothing",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_unknown_quality_file_never_meets_a_cutoff_the_profile_does_not_rank() {
        // The API stores a profile whose cutoff is allowed but absent from its
        // preference order; an unranked Unknown file then meets that cutoff for
        // the upgrade gate, and must still not unmonitor the movie.
        let TestStorage { storage, dir: _dir } = storage().await;
        let movie_id = movie_with_file(&storage, QualityTier::Unknown).await;
        let profile_id = storage
            .movies()
            .by_id(movie_id)
            .await
            .expect("read movie")
            .expect("movie row")
            .movie
            .quality_profile_id;
        storage
            .quality_profiles()
            .update(
                profile_id,
                &QualityProfileUpdate {
                    profile: QualityProfile {
                        name: "unranked cutoff".to_owned(),
                        media_type: MediaType::Movies,
                        allowed: BTreeSet::from([QualityTier::WebDl1080p, QualityTier::Unknown]),
                        preferred_order: vec![QualityTier::WebDl1080p],
                        upgrade_allowed: true,
                        cutoff: QualityTier::Unknown,
                        language: ProfileLanguage::Any,
                    },
                },
            )
            .await
            .expect("update profile")
            .expect("profile row");

        after_movie_import(&storage, movie_id, at(IMPORTED_AT)).await;

        assert!(
            movie_monitored(&storage, movie_id).await,
            "a file of unknown quality never brings a movie to its cutoff",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn nothing_is_unmonitored_while_the_switch_is_off() {
        let TestStorage { storage, dir: _dir } = storage().await;
        switch(&storage, false).await;
        let movie_id = movie_with_file(&storage, QualityTier::WebDl1080p).await;
        let (series_id, _season_id, episodes) = series_with_files(
            &storage,
            SeriesStatus::Ended,
            &[Some(QualityTier::WebDl1080p)],
        )
        .await;
        let album_id = album_with_files(&storage, &[Held::File(Some(QualityTier::Flac))]).await;

        after_movie_import(&storage, movie_id, at(IMPORTED_AT)).await;
        after_episode_import(&storage, series_id, &episodes, at(IMPORTED_AT)).await;
        after_album_import(&storage, album_id, at(IMPORTED_AT)).await;

        assert_eq!(
            (
                (true, vec![true], true),
                [Vec::new(), Vec::new(), Vec::new()]
            ),
            (
                (
                    movie_monitored(&storage, movie_id).await,
                    episodes_monitored(&storage, series_id).await,
                    album_monitored(&storage, album_id).await,
                ),
                [
                    events(&storage, ActivitySubject::Movie(movie_id)).await,
                    events(&storage, ActivitySubject::Episode(episodes[0])).await,
                    events(&storage, ActivitySubject::Album(album_id)).await,
                ],
            ),
            "with the switch off every item at its cutoff stays monitored and nothing is \
             recorded",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_continuing_series_unmonitors_the_episode_and_keeps_its_season_monitored() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, season_id, episodes) = series_with_files(
            &storage,
            SeriesStatus::Continuing,
            &[Some(QualityTier::WebDl1080p)],
        )
        .await;

        after_episode_import(&storage, series_id, &episodes, at(IMPORTED_AT)).await;
        let series = storage
            .series()
            .by_id(series_id)
            .await
            .expect("by_id")
            .expect("series");
        storage
            .series()
            .refresh(
                series_id,
                &test_util::metadata_of(&series),
                &[NewSeasonWithEpisodes {
                    season: NewSeason {
                        series_id,
                        number: 1,
                        monitored: true,
                    },
                    episodes: vec![NewEpisode {
                        series_id,
                        season_id,
                        number: 2,
                        absolute_number: Some(2),
                        title: None,
                        aired_at: Some(at(400)),
                        monitored: true,
                    }],
                }],
                at(500),
            )
            .await
            .expect("a refresh adds the next episode");

        assert_eq!(
            (
                (vec![false, true], true),
                (vec![unmonitored_at_import()], Vec::new()),
            ),
            (
                (
                    episodes_monitored(&storage, series_id).await,
                    season_monitored(&storage, season_id).await,
                ),
                (
                    events(&storage, ActivitySubject::Episode(episodes[0])).await,
                    events(&storage, ActivitySubject::Season(season_id)).await,
                ),
            ),
            "the landed episode is unmonitored and recorded, the season is not, so the next \
             episode arrives monitored",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_ended_series_whose_season_is_at_cutoff_reads_unmonitored() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, season_id, episodes) = series_with_files(
            &storage,
            SeriesStatus::Ended,
            &[Some(QualityTier::WebDl1080p), Some(QualityTier::WebDl1080p)],
        )
        .await;

        after_episode_import(&storage, series_id, &episodes, at(IMPORTED_AT)).await;

        assert_eq!(
            (
                (vec![false, false], false, false),
                vec![vec![unmonitored_at_import()]; 3],
            ),
            (
                (
                    episodes_monitored(&storage, series_id).await,
                    season_monitored(&storage, season_id).await,
                    series_monitored(&storage, series_id).await,
                ),
                vec![
                    events(&storage, ActivitySubject::Episode(episodes[0])).await,
                    events(&storage, ActivitySubject::Episode(episodes[1])).await,
                    events(&storage, ActivitySubject::Season(season_id)).await,
                ],
            ),
            "every episode and the season are unmonitored, each flip recorded once, so the \
             series reads unmonitored",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_ended_series_season_with_an_episode_below_cutoff_stays_monitored() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, season_id, episodes) = series_with_files(
            &storage,
            SeriesStatus::Ended,
            &[Some(QualityTier::WebDl1080p), Some(QualityTier::WebDl720p)],
        )
        .await;

        after_episode_import(&storage, series_id, &episodes, at(IMPORTED_AT)).await;

        assert_eq!(
            (vec![false, true], true),
            (
                episodes_monitored(&storage, series_id).await,
                season_monitored(&storage, season_id).await,
            ),
            "only the episode at its cutoff is unmonitored; its season still wants the other",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_episode_with_an_unclassified_file_stays_monitored() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (series_id, season_id, episodes) =
            series_with_files(&storage, SeriesStatus::Ended, &[None]).await;

        after_episode_import(&storage, series_id, &episodes, at(IMPORTED_AT)).await;

        assert_eq!(
            (vec![true], true),
            (
                episodes_monitored(&storage, series_id).await,
                season_monitored(&storage, season_id).await,
            ),
            "a file of unknown quality never reads as at the cutoff",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_album_whose_wanted_tracks_are_all_flac_is_unmonitored() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_id = album_with_files(
            &storage,
            &[
                Held::File(Some(QualityTier::Flac)),
                Held::File(Some(QualityTier::Flac)),
                Held::Nothing,
            ],
        )
        .await;
        let optional = storage
            .tracks()
            .by_album(album_id)
            .await
            .expect("read tracks")
            .last()
            .expect("the file-less track")
            .id;
        storage
            .tracks()
            .mark_edition_extras(album_id, &[optional], at(400))
            .await
            .expect("the file-less track is optional");

        after_album_import(&storage, album_id, at(IMPORTED_AT)).await;

        assert_eq!(
            (false, vec![unmonitored_at_import()]),
            (
                album_monitored(&storage, album_id).await,
                events(&storage, ActivitySubject::Album(album_id)).await,
            ),
            "every wanted track is at the cutoff, the optional track is not wanted, and the \
             flip is recorded once",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn a_mixed_flac_and_mp3_album_stays_monitored() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_id = album_with_files(
            &storage,
            &[
                Held::File(Some(QualityTier::Flac)),
                Held::File(Some(QualityTier::Mp3_320)),
            ],
        )
        .await;

        after_album_import(&storage, album_id, at(IMPORTED_AT)).await;

        assert!(
            album_monitored(&storage, album_id).await,
            "an MP3 track under a FLAC cutoff keeps the album monitored",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_album_with_an_unclassified_track_file_stays_monitored() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_id = album_with_files(
            &storage,
            &[Held::File(Some(QualityTier::Flac)), Held::File(None)],
        )
        .await;

        after_album_import(&storage, album_id, at(IMPORTED_AT)).await;

        assert!(
            album_monitored(&storage, album_id).await,
            "a track file of unknown quality keeps the album monitored",
        );
        storage.close().await;
    }

    #[tokio::test]
    async fn an_album_missing_a_wanted_track_stays_monitored() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let album_id = album_with_files(
            &storage,
            &[Held::File(Some(QualityTier::Flac)), Held::Nothing],
        )
        .await;

        after_album_import(&storage, album_id, at(IMPORTED_AT)).await;

        assert!(
            album_monitored(&storage, album_id).await,
            "an album still missing a wanted track is not done",
        );
        storage.close().await;
    }
}
