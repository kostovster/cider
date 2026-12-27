use std::collections::{BTreeMap, HashSet};

use jiff::Timestamp;
use jiff::tz::TimeZone;

use cider_core::{AlbumMetadata, DAY, MbId, MediaType, MetadataProfile, VARIOUS_ARTISTS_MBID};
use cider_events::{LibraryChange, LibraryChangeAction, LibraryPublisher};
use cider_metadata::{MetadataError, MusicMetadataProviderCore};
use cider_storage::{DueDiscography, Storage, StorageError};

use super::TickMetrics;

// The most artists whose release groups one track-refresh tick reads: at the
// 15-minute tick that is 384 a day, so a weekly pass over a few hundred
// artists spreads across the week. The provider keeps MusicBrainz at
// one request a second whatever the count.
const CHECKS_PER_TICK: u32 = 4;

const RECHECK_DAYS: i32 = 7;

/// Re-read the release groups of the artists whose check is a week old or
/// never ran, whether or not any of their albums is monitored, a few per call,
/// mark each of an artist's albums as listed or left out by what was read,
/// store the release date it gives for one, and add each group the library
/// neither holds nor had deleted as an album, telling `library` of each artist
/// that gained an album or had one's date changed; nothing is removed. Various
/// Artists is only stamped as checked.
pub async fn recheck_due(
    storage: &Storage,
    provider: &dyn MusicMetadataProviderCore,
    library: &dyn LibraryPublisher,
    now: Timestamp,
) -> TickMetrics {
    match storage
        .artists()
        .discography_due(now - DAY * RECHECK_DAYS, CHECKS_PER_TICK)
        .await
    {
        Ok(artists) => {
            let mut metrics = TickMetrics::default();
            for artist in &artists {
                metrics.merge(recheck(storage, provider, library, artist, now).await);
            }
            metrics
        }
        Err(err) => {
            tracing::warn!(error = %err, "music discography re-check could not list the artists due");
            TickMetrics::recheck_failure()
        }
    }
}

async fn recheck(
    storage: &Storage,
    provider: &dyn MusicMetadataProviderCore,
    library: &dyn LibraryPublisher,
    artist: &DueDiscography,
    now: Timestamp,
) -> TickMetrics {
    // Its list is far too long to read. The stamp still goes on: a track-less
    // album is tried again only once its artist's is newer.
    if artist.mb_id.as_str() == VARIOUS_ARTISTS_MBID {
        return add_and_stamp(storage, library, artist, Vec::new(), now).await;
    }
    match provider.artist_release_groups(&artist.mb_id).await {
        Ok(release_groups) => {
            note_add_and_stamp(storage, library, artist, release_groups, now).await
        }
        // An artist MusicBrainz no longer knows lists nothing new.
        Err(MetadataError::NotFound) => {
            add_and_stamp(storage, library, artist, Vec::new(), now).await
        }
        // The provider refuses such an artist on every read, so a retry cannot pass.
        Err(err @ MetadataError::TooManyReleaseGroups { .. }) => {
            tracing::warn!(artist_id = artist.id, error = %err, "music discography re-check cannot read the artist's release groups; it is checked again next week");
            add_and_stamp(storage, library, artist, Vec::new(), now).await
        }
        Err(err) => {
            tracing::warn!(artist_id = artist.id, error = %err, "music discography re-check could not read the artist's release groups; a later tick retries");
            TickMetrics::recheck_failure()
        }
    }
}

struct Noted {
    // Marked as listed or left out anew.
    marked: u64,
    dated: u64,
}

// Only a list the provider read whole marks the artist's albums, so a refusal never marks every album left out.
async fn note_add_and_stamp(
    storage: &Storage,
    library: &dyn LibraryPublisher,
    artist: &DueDiscography,
    release_groups: Vec<AlbumMetadata>,
    now: Timestamp,
) -> TickMetrics {
    match note(storage, artist, &release_groups).await {
        Ok(noted) => {
            let added = add_and_stamp(storage, library, artist, release_groups, now).await;
            // An artist that gained an album was told of already.
            if 0 < noted.dated && added.albums_added == 0 {
                super::tell(library, artist.id);
            }
            TickMetrics {
                albums_noted: noted.marked,
                ..added
            }
        }
        Err(err) => {
            tracing::warn!(artist_id = artist.id, error = %err, "music discography re-check could not note what the artist's discography says of its albums; a later tick retries");
            TickMetrics::recheck_failure()
        }
    }
}

async fn note(
    storage: &Storage,
    artist: &DueDiscography,
    release_groups: &[AlbumMetadata],
) -> Result<Noted, StorageError> {
    let listed: Vec<MbId> = release_groups
        .iter()
        .map(|album| album.mb_id.clone())
        .collect();
    let dates: BTreeMap<MbId, Timestamp> = release_groups
        .iter()
        .filter_map(|album| {
            album
                .first_release
                .map(|released| (album.mb_id.clone(), released.first_day()))
        })
        .collect();
    let albums = storage.albums();
    let marked = albums.note_discography(artist.id, &listed).await?;
    let dated = albums.note_release_dates(artist.id, &dates).await?;
    if 0 < dated {
        tracing::info!(
            artist_id = artist.id,
            albums = dated,
            "music discography re-check stored other release dates",
        );
    }
    Ok(Noted { marked, dated })
}

async fn add_and_stamp(
    storage: &Storage,
    library: &dyn LibraryPublisher,
    artist: &DueDiscography,
    release_groups: Vec<AlbumMetadata>,
    now: Timestamp,
) -> TickMetrics {
    match add_new(storage, artist, release_groups).await {
        Ok(added) => {
            if 0 < added {
                library.publish_library(LibraryChange::new(
                    MediaType::Music,
                    LibraryChangeAction::Added,
                    artist.id,
                ));
            }
            if let Err(err) = storage
                .artists()
                .mark_discography_checked(artist.id, now)
                .await
            {
                tracing::warn!(artist_id = artist.id, error = %err, "music discography re-check could not record the check; a later tick repeats it");
            }
            TickMetrics {
                discographies_checked: 1,
                albums_added: added,
                ..TickMetrics::default()
            }
        }
        Err(err) => {
            tracing::warn!(artist_id = artist.id, error = %err, "music discography re-check could not add the artist's new albums; a later tick retries");
            TickMetrics::recheck_failure()
        }
    }
}

// Add each of `release_groups` the artist neither holds an album of nor had one
// deleted from, returning how many were added. A group another artist's album
// holds stays that artist's.
async fn add_new(
    storage: &Storage,
    artist: &DueDiscography,
    release_groups: Vec<AlbumMetadata>,
) -> Result<usize, StorageError> {
    let mut skipped: HashSet<MbId> = storage
        .albums()
        .by_artist(artist.id)
        .await?
        .into_iter()
        .filter_map(|album| album.mb_id)
        .collect();
    skipped.extend(storage.albums().deleted_release_groups(artist.id).await?);
    let profile = storage
        .metadata_profiles()
        .by_id(artist.metadata_profile_id)
        .await?;
    let mut added = 0;
    for album in release_groups
        .into_iter()
        .filter(|album| !skipped.contains(&album.mb_id))
    {
        let monitored = monitored_on_arrival(artist, profile.as_ref(), &album);
        let title = album.title.clone();
        let created = match storage
            .albums()
            .create(&crate::music::new_album(artist.id, album, monitored))
            .await
        {
            Ok(_) => Ok(true),
            Err(StorageError::AlreadyExists(_)) => Ok(false),
            Err(err) => Err(err),
        }?;
        if created {
            added += 1;
            tracing::info!(artist_id = artist.id, album = %title, monitored, "music discography re-check added a new album");
        }
    }
    Ok(added)
}

// An artist's new album is monitored when its metadata profile allows
// the album's type and the album came out no earlier than the year the artist
// was added; an album with no date counts as new.
fn monitored_on_arrival(
    artist: &DueDiscography,
    profile: Option<&MetadataProfile>,
    album: &AlbumMetadata,
) -> bool {
    profile.is_some_and(|profile| profile.allowed_release_types.contains(&album.release_type))
        && album.first_release.is_none_or(|released| {
            i32::from(artist.added_at.to_zoned(TimeZone::UTC).year()) <= i32::from(released.year())
        })
}
