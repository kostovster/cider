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
mod test;
