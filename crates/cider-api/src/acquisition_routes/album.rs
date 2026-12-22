//! `GET /api/albums/{id}/acquisition` — why an album is or is not downloading.

use axum::Json;
use axum::extract::{Path, State};
use cider_common::error::CiderError;
use cider_core::{GrabTargetKind, SearchedItem, Sought};
use cider_search::AdapterCache;
use cider_storage::{
    ActivitySubject, AlbumFileCounts, GrabRecord, JudgedRelease, MatcherVersion, RetryScope,
    Storage,
};
use jiff::Timestamp;

use crate::acquisition_routes::shared::{self, ItemRows};
use crate::acquisition_routes::view::{AcquisitionFacts, AcquisitionGate, AcquisitionStatusView};
use crate::config_routes::time;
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
    State(clients): State<AdapterCache>,
    Path(id): Path<i64>,
) -> Result<Json<AcquisitionStatusView>, CiderError> {
    album_status(&storage, &clients, &hub, id, time::now_whole_second())
        .await
        .map(Json)
}

// Its wanted tracks are the ones the music loop counts ([`cider_storage::TrackRepo::wanted_by_album`]); every other file-less track is optional.
async fn album_status(
    storage: &Storage,
    clients: &AdapterCache,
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
            && shared::target_in_flight(storage, clients, hub, GrabTargetKind::Album, id).await?,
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
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use cider_common::error::CiderError;
    use cider_common::rfc3339;
    use cider_core::{GrabStatus, GrabTargetKind, MediaType, ReleaseType, TrackerKind};
    use cider_import::MATCHER_VERSION;
    use cider_search::AdapterCache;
    use cider_storage::test_util::{Placement, TestStorage, at, storage};
    use cider_storage::{
        ActivitySubject, BlocklistKind, GrabTarget, GrabbedBy, MatcherVersion, NewAlbum, NewArtist,
        NewGrab, NewTrack, NewTrackFile, Storage, TargetSearchOutcome,
    };

    use super::album_status;
    use crate::acquisition_routes::fixtures::{HOUR, dead_post, indexer};
    use crate::acquisition_routes::view::{
        AcquisitionGate, AcquisitionStatusView, AcquisitionVerdict, JudgedOutcome,
        JudgedReleaseView, LastSearchOutcomeView, SearchResultView, SkippedIndexerView,
    };
    use crate::ws::EventHub;

    async fn album(
        storage: &Storage,
        title: &str,
        released_at: i64,
        tracks: u16,
    ) -> (i64, Vec<i64>) {
        let Placement {
            root_folder_id,
            quality_profile_id,
        } = Placement::on_seeded_profile(
            storage,
            MediaType::Music,
            &format!("/data/music/{title}"),
        )
        .await;
        let metadata_profile_id = storage
            .metadata_profiles()
            .list()
            .await
            .expect("metadata profiles")
            .first()
            .expect("a seeded metadata profile")
            .id;
        let artist = storage
            .artists()
            .create(&NewArtist {
                mb_id: None,
                name: "Pink Floyd".to_owned(),
                sort_name: "Pink Floyd".to_owned(),
                country: None,
                genres: Vec::new(),
                metadata_profile_id,
                quality_profile_id,
                root_folder_id,
                path: None,
                added_at: at(1),
            })
            .await
            .expect("artist")
            .id;
        let album = storage
            .albums()
            .create(&NewAlbum {
                artist_id: artist,
                mb_id: None,
                title: title.to_owned(),
                release_type: ReleaseType::Album,
                released_at: Some(at(released_at)),
                monitored: true,
            })
            .await
            .expect("album")
            .id;
        let mut ids = Vec::new();
        for track_number in 1..=tracks {
            ids.push(
                storage
                    .tracks()
                    .create(&NewTrack {
                        album_id: album,
                        mb_id: None,
                        disc_number: 1,
                        track_number,
                        title: format!("Track {track_number}"),
                        duration_ms: None,
                    })
                    .await
                    .expect("track")
                    .id,
            );
        }
        (album, ids)
    }

    async fn status_of(storage: &Storage, id: i64, now: i64) -> AcquisitionStatusView {
        album_status(
            storage,
            &AdapterCache::default(),
            &EventHub::new(),
            id,
            at(now),
        )
        .await
        .expect("album status")
    }

    #[tokio::test]
    async fn an_album_says_how_its_last_search_ended() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (album, _tracks) = album(&storage, "Animals", HOUR, 2).await;
        storage
            .activity_events()
            .record_search_outcome(
                ActivitySubject::Album(album),
                &TargetSearchOutcome::Grabbed {
                    candidates: 3,
                    release_title: "Pink Floyd - Animals (1977) [FLAC]".to_owned(),
                }
                .into(),
                at(12 * HOUR),
            )
            .await
            .expect("record the outcome");

        assert_eq!(
            Some(LastSearchOutcomeView {
                since: rfc3339::print(at(12 * HOUR)),
                season_pack: false,
                result: SearchResultView::Grabbed {
                    candidates: 3,
                    release_title: "Pink Floyd - Animals (1977) [FLAC]".to_owned(),
                },
            }),
            status_of(&storage, album, 13 * HOUR).await.last_outcome,
        );
    }

    #[tokio::test]
    async fn an_unknown_album_is_not_found() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let result = album_status(
            &storage,
            &AdapterCache::default(),
            &EventHub::new(),
            999,
            at(HOUR),
        )
        .await;
        assert!(matches!(result, Err(CiderError::NotFound)), "{result:?}");
    }

    #[tokio::test]
    async fn an_album_missing_only_optional_tracks_is_complete_with_a_note() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (album, tracks) = album(&storage, "Animals", HOUR, 3).await;
        storage
            .track_files()
            .insert(&NewTrackFile {
                track_id: tracks[0],
                path: "/data/music/Pink Floyd/Animals/01.flac".to_owned(),
                size_bytes: 1,
                quality: None,
                parsed: None,
                imported_at: at(2 * HOUR),
                grab_id: None,
            })
            .await
            .expect("track file");
        storage
            .tracks()
            .mark_edition_extras(album, &tracks[1..], at(3 * HOUR))
            .await
            .expect("mark the bonus tracks optional");

        let view = status_of(&storage, album, 13 * HOUR).await;
        assert_eq!(
            (
                AcquisitionVerdict::Complete,
                vec![AcquisitionGate::OnlyOptionalMissing { optional_tracks: 2 }],
            ),
            (view.verdict, view.gates),
        );
    }

    #[tokio::test]
    async fn an_album_waits_for_its_track_list_then_for_its_release() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (trackless, _) = album(&storage, "Animals", HOUR, 0).await;
        let (unreleased, _) = album(&storage, "Pulse", 30 * HOUR, 1).await;

        assert_eq!(
            vec![AcquisitionGate::NoTracks],
            status_of(&storage, trackless, 13 * HOUR).await.gates,
        );
        assert_eq!(
            vec![AcquisitionGate::NotReleased {
                released_at: rfc3339::print(at(30 * HOUR)),
            }],
            status_of(&storage, unreleased, 13 * HOUR).await.gates,
        );
    }

    #[tokio::test]
    async fn an_unreleased_album_with_no_track_list_names_both_gates() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (album, _) = album(&storage, "Pulse", 30 * HOUR, 0).await;

        assert_eq!(
            vec![
                AcquisitionGate::NoTracks,
                AcquisitionGate::NotReleased {
                    released_at: rfc3339::print(at(30 * HOUR)),
                },
            ],
            status_of(&storage, album, 13 * HOUR).await.gates,
        );
    }

    #[tokio::test]
    async fn an_album_whose_tracks_are_all_edition_extras_says_so() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (missing_extras, tracks) = album(&storage, "Animals", HOUR, 2).await;
        storage
            .tracks()
            .mark_edition_extras(missing_extras, &tracks, at(2 * HOUR))
            .await
            .expect("mark every track optional");
        let (filed_extras, tracks) = album(&storage, "Meddle", HOUR, 1).await;
        storage
            .tracks()
            .mark_edition_extras(filed_extras, &tracks, at(2 * HOUR))
            .await
            .expect("mark the track optional");
        storage
            .track_files()
            .insert(&NewTrackFile {
                track_id: tracks[0],
                path: "/data/music/Pink Floyd/Meddle/01.flac".to_owned(),
                size_bytes: 1,
                quality: None,
                parsed: None,
                imported_at: at(3 * HOUR),
                grab_id: None,
            })
            .await
            .expect("an extra imported later");

        let view = status_of(&storage, missing_extras, 13 * HOUR).await;
        assert_eq!(
            (
                AcquisitionVerdict::Waiting,
                vec![AcquisitionGate::OnlyOptionalMissing { optional_tracks: 2 }],
            ),
            (view.verdict, view.gates),
            "no wanted track: the loop skips the album, and the panel says why",
        );
        assert_eq!(
            vec![AcquisitionGate::NoStandardTracks],
            status_of(&storage, filed_extras, 13 * HOUR).await.gates,
        );
    }

    #[tokio::test]
    async fn an_album_lists_the_releases_the_current_matcher_judged() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (album, _) = album(&storage, "Animals", HOUR, 2).await;
        let target = GrabTarget {
            kind: GrabTargetKind::Album,
            id: album,
        };
        let mut judged = Vec::new();
        for (release_id, handle, outcome, matcher_version) in [
            (
                "rid-partial",
                "peer/Animals",
                Some(GrabStatus::Imported),
                MATCHER_VERSION,
            ),
            (
                "rid-unmatched",
                "peer/Animals [FLAC]",
                None,
                MATCHER_VERSION,
            ),
            (
                "rid-old-matcher",
                "peer/Animals (old)",
                None,
                MATCHER_VERSION - 1,
            ),
        ] {
            let grab = storage
                .grab_history()
                .insert(&NewGrab {
                    release_id: release_id.to_owned(),
                    title: format!("{release_id} title"),
                    indexer: None,
                    download_client: 1,
                    external_id: Some(handle.to_owned()),
                    target: None,
                    media_target: Some(target),
                    by: GrabbedBy::Cider,
                    status: GrabStatus::Grabbed,
                    grabbed_at: 2 * HOUR,
                })
                .await
                .expect("grab")
                .id;
            match outcome {
                Some(status) => {
                    storage
                        .grab_history()
                        .mark_status(grab, status, 1_000)
                        .await
                }
                None => {
                    storage
                        .grab_history()
                        .fail_by_id(grab, "unmatched", 1_000)
                        .await
                }
            }
            .expect("retire the grab");
            storage
                .grab_history()
                .stamp_matcher_version(1, handle, album, MatcherVersion::new(matcher_version))
                .await
                .expect("stamp the verdict");
            judged.push(grab);
        }

        let view = status_of(&storage, album, 13 * HOUR).await;
        assert_eq!(
            vec![
                JudgedReleaseView {
                    id: judged[1],
                    release_title: "rid-unmatched title".to_owned(),
                    indexer: None,
                    grabbed_at: 2 * HOUR,
                    outcome: JudgedOutcome::Rejected,
                },
                JudgedReleaseView {
                    id: judged[0],
                    release_title: "rid-partial title".to_owned(),
                    indexer: None,
                    grabbed_at: 2 * HOUR,
                    outcome: JudgedOutcome::Imported,
                },
            ],
            view.judged,
            "an older matcher's verdict is searched again, so it is not listed",
        );
        assert_eq!(2, view.judged_total);
        assert_eq!(AcquisitionVerdict::Searching, view.verdict);
    }

    #[tokio::test]
    async fn a_lifted_blocklist_entry_takes_its_release_off_the_judged_list() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (album, _) = album(&storage, "Animals", HOUR, 2).await;
        let grabs = storage.grab_history();
        let grab = grabs
            .insert(&NewGrab {
                release_id: "rid-unmatched".to_owned(),
                title: "Pink Floyd - Animals (Instrumentals) [FLAC]".to_owned(),
                indexer: None,
                download_client: 1,
                external_id: Some("h-unmatched".to_owned()),
                target: None,
                media_target: Some(GrabTarget {
                    kind: GrabTargetKind::Album,
                    id: album,
                }),
                by: GrabbedBy::Cider,
                status: GrabStatus::Grabbed,
                grabbed_at: 2 * HOUR,
            })
            .await
            .expect("grab");
        assert!(
            storage
                .blocklist()
                .insert_for_grab(
                    &grab,
                    "completed download matched no track of its album",
                    3 * HOUR,
                    BlocklistKind::Matcher {
                        version: MatcherVersion::new(MATCHER_VERSION),
                    },
                )
                .await
                .expect("the matcher entry"),
            "the matcher entry is written",
        );
        grabs
            .fail_by_id(
                grab.id,
                "completed download matched no track of its album",
                3 * HOUR,
            )
            .await
            .expect("retire the grab");
        grabs
            .stamp_matcher_version(
                1,
                "h-unmatched",
                album,
                MatcherVersion::new(MATCHER_VERSION),
            )
            .await
            .expect("stamp the verdict");

        assert!(
            storage
                .blocklist()
                .remove("rid-unmatched")
                .await
                .expect("lift the entry"),
            "the entry existed",
        );
        let view = status_of(&storage, album, 13 * HOUR).await;

        assert_eq!(
            (
                Vec::<JudgedReleaseView>::new(),
                0,
                AcquisitionVerdict::Searching
            ),
            (view.judged, view.judged_total, view.verdict),
            "the lifted copy is neither judged nor stopping the album",
        );
    }

    #[tokio::test]
    async fn an_album_lists_an_unhealthy_soulseek_indexer_beside_the_torrent_ones() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (album, _) = album(&storage, "Animals", HOUR, 2).await;
        let tracker = indexer(&storage, "tracker", TrackerKind::Torznab, true, "unhealthy").await;
        let slskd = indexer(&storage, "slskd", TrackerKind::Soulseek, true, "unhealthy").await;
        let skipped = |id: i64, name: &str| SkippedIndexerView {
            id,
            name: name.to_owned(),
            cause: cider_search::SourceCauseView::Unreachable,
            until: 9 * HOUR + 900,
            detail: format!("{name} timed out"),
        };

        assert_eq!(
            vec![skipped(tracker, "tracker"), skipped(slskd, "slskd")],
            status_of(&storage, album, 13 * HOUR).await.skipped_sources,
            "an album search reaches Soulseek as well as the torrent fan-out",
        );
    }

    #[tokio::test]
    async fn an_album_is_scheduled_from_its_own_last_search() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (album, _) = album(&storage, "Animals", HOUR, 2).await;
        let artist = storage
            .albums()
            .by_id(album)
            .await
            .expect("album read")
            .expect("album")
            .artist_id;
        storage
            .artists()
            .mark_searched(artist, at(11 * HOUR))
            .await
            .expect("stamp the artist");
        storage
            .albums()
            .mark_searched(album, at(12 * HOUR))
            .await
            .expect("stamp the album");

        let view = status_of(&storage, album, 13 * HOUR).await;
        assert_eq!(
            (
                Some(rfc3339::print(at(12 * HOUR))),
                Some(rfc3339::print(at(16 * HOUR))),
            ),
            (view.last_search_at, view.next_search_at),
        );
    }

    #[tokio::test]
    async fn an_album_whose_usenet_post_died_after_its_artists_stamp_or_before_it_is_tried_now() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (album, _) = album(&storage, "Animals", HOUR, 2).await;
        let artist = storage
            .albums()
            .by_id(album)
            .await
            .expect("album read")
            .expect("album")
            .artist_id;
        storage
            .albums()
            .mark_searched(album, at(10 * HOUR))
            .await
            .expect("stamp the album");
        dead_post(
            &storage,
            GrabTarget {
                kind: GrabTargetKind::Album,
                id: album,
            },
            11 * HOUR,
        )
        .await;
        let mut next = Vec::new();

        for artist_stamp in [10 * HOUR, 12 * HOUR] {
            storage
                .artists()
                .mark_searched(artist, at(artist_stamp))
                .await
                .expect("stamp the artist");
            next.push(status_of(&storage, album, 13 * HOUR).await.next_search_at);
        }

        assert_eq!(vec![Some(rfc3339::print(at(13 * HOUR))); 2], next);
    }

    #[tokio::test]
    async fn a_released_album_missing_a_wanted_track_is_searched() {
        let TestStorage { storage, dir: _dir } = storage().await;
        let (album, _) = album(&storage, "Animals", HOUR, 2).await;

        let view = status_of(&storage, album, 13 * HOUR).await;
        assert_eq!(
            (
                AcquisitionVerdict::Searching,
                Vec::new(),
                None,
                Some(rfc3339::print(at(13 * HOUR))),
            ),
            (
                view.verdict,
                view.gates,
                view.last_search_at,
                view.next_search_at
            ),
            "never searched: due now",
        );
    }
}
