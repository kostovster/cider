//! `GET /api/albums/{id}/acquisition` — why an album is or is not downloading.

use axum::Json;
use axum::extract::{Path, State};
use cider_common::error::CiderError;
use cider_core::{GrabTargetKind, SearchedItem, Sought};
use cider_storage::{
    ActivitySubject, AlbumFileCounts, GrabRecord, JudgedRelease, MatcherVersion, RetryScope,
    Storage,
};
use jiff::Timestamp;

use crate::acquisition_routes::shared::{self, ItemRows};
use crate::acquisition_routes::view::{AcquisitionFacts, AcquisitionGate, AcquisitionStatusView};
use crate::config_routes::time;
use crate::library_state::InFlight;
use crate::ws::EventHub;

/// `GET /api/albums/{id}/acquisition` — why an album is or is not downloading.
#[utoipa::path(
    get,
    path = "/api/albums/{id}/acquisition",
    tag = "albums",
    params(("id" = i64, Path, description = "Album id")),
    responses(
        (status = 200, description = "The album's acquisition status", body = AcquisitionStatusView),
        (status = 404, description = "No such album")
    ),
    security(("api_key" = []))
)]
pub async fn album_acquisition(
    State(storage): State<Storage>,
    State(hub): State<EventHub>,
    Path(id): Path<i64>,
) -> Result<Json<AcquisitionStatusView>, CiderError> {
    album_status(&storage, &hub, id, time::now_whole_second())
        .await
        .map(Json)
}

// Its wanted tracks are the ones the music loop counts ([`cider_storage::TrackRepo::wanted_by_album`]); every other file-less track is optional.
async fn album_status(
    storage: &Storage,
    hub: &EventHub,
    id: i64,
    now: Timestamp,
) -> Result<AcquisitionStatusView, CiderError> {
    let Some(album) = storage.albums().by_id(id).await? else {
        return Err(CiderError::NotFound);
    };
    let Some(artist) = storage.artists().by_id(album.artist_id).await? else {
        return Err(CiderError::NotFound);
    };
    let files = storage.tracks().album_file_counts(id).await?;
    let open = storage
        .grab_history()
        .has_open_grab(GrabTargetKind::Album, id)
        .await?;
    let retries = storage
        .grab_history()
        .retries_owed(RetryScope::Artist(artist.id), now)
        .await?;
    let has_tracks = files.has_wanted_tracks();
    let mut upcoming = Vec::new();
    if !has_tracks {
        upcoming.push(no_wanted_tracks_gate(&files));
    }
    upcoming.extend(
        album
            .released_at
            .filter(|released| now < *released)
            .map(AcquisitionGate::not_released),
    );
    let facts = AcquisitionFacts {
        monitored: album.monitored,
        state: cider_core::album_state(
            album.released_at,
            now,
            has_tracks,
            files.all_wanted_filed(),
            open,
        ),
        upcoming,
        open_grab: open,
        in_flight: open
            && InFlight::read(storage, hub)
                .await?
                .has(GrabTargetKind::Album, id),
        better_copy: None,
        optional_missing: files.optional_missing,
        failures: storage.track_history().album_failures(id).await?,
        searched: SearchedItem {
            last_search_at: storage.albums().last_search_at(id).await?,
            sought: Sought::Missing {
                since: album.missing_since(artist.added_at),
            },
            owes_retry: retries.contains(&id),
        },
        scope_last_search_at: artist.last_search_at,
        cadence: shared::cadence(storage).await?,
    };
    let grabs = storage
        .grab_history()
        .for_target(GrabTargetKind::Album, id)
        .await?;
    let blocklisted = storage
        .blocklist()
        .for_target(GrabTargetKind::Album, id)
        .await?;
    let judged = storage
        .grab_history()
        .judged_releases(id, MatcherVersion::new(cider_import::MATCHER_VERSION))
        .await?;
    let judged_grabs = grabs
        .iter()
        .filter(|grab| judged.iter().any(|release| is_release(release, grab)))
        .cloned()
        .collect();
    let records = shared::records(
        storage,
        GrabTargetKind::Album,
        ItemRows {
            grabs,
            blocklisted,
            judged: judged_grabs,
            outcome_subjects: vec![ActivitySubject::Album(id)],
        },
        now,
    )
    .await?;
    Ok(AcquisitionStatusView::assemble(&facts, records, None, now))
}

// By the same identity the music search compares a candidate on: its release id and its client-side handle.
fn is_release(release: &JudgedRelease, grab: &GrabRecord) -> bool {
    release.release_id == grab.release_id && release.external_id == grab.external_id
}

// Why an album the music loop counts no wanted track on is not searched: it has no track list yet, or every track is off its standard edition.
const fn no_wanted_tracks_gate(files: &AlbumFileCounts) -> AcquisitionGate {
    if files.total == 0 {
        AcquisitionGate::NoTracks
    } else if 0 < files.optional_missing {
        AcquisitionGate::OnlyOptionalMissing {
            optional_tracks: files.optional_missing,
        }
    } else {
        AcquisitionGate::NoStandardTracks
    }
}

#[cfg(test)]
mod tests;
