use axum::extract::{Path, State};
use jiff::Timestamp;

use cider_api::acquisition_routes::album::album_acquisition;
use cider_api::acquisition_routes::view::AcquisitionVerdict;
use cider_api::ws::EventHub;
use cider_core::QualityTier;
use cider_search::AdapterCache;
use cider_storage::Storage;
use cider_storage::test_util::{self, TestStorage, at, storage};

use super::super::album_is_wanted;
use super::seed_artist_album_tracks_released;

// 2100-01-01, after any clock these tests run on.
const FUTURE: i64 = 4_102_444_800;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    AllFiled,
    OneMissing,
    OnlyOptionalMissing,
    FutureDated,
    Unmonitored,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct GateReads {
    loop_wants: bool,
    verdict: AcquisitionVerdict,
}

#[tokio::test]
async fn the_loops_album_gate_agrees_with_the_acquisition_read() {
    let mut seen = Vec::new();
    for shape in [
        Shape::AllFiled,
        Shape::OneMissing,
        Shape::OnlyOptionalMissing,
        Shape::FutureDated,
        Shape::Unmonitored,
    ] {
        seen.push((shape, gate_reads(shape).await));
    }

    let reads = |loop_wants, verdict| GateReads {
        loop_wants,
        verdict,
    };
    assert_eq!(
        vec![
            (Shape::AllFiled, reads(false, AcquisitionVerdict::Complete)),
            (
                Shape::OneMissing,
                reads(true, AcquisitionVerdict::Searching)
            ),
            (
                Shape::OnlyOptionalMissing,
                reads(false, AcquisitionVerdict::Complete)
            ),
            (
                Shape::FutureDated,
                reads(false, AcquisitionVerdict::Waiting)
            ),
            (
                Shape::Unmonitored,
                reads(false, AcquisitionVerdict::NotMonitored)
            ),
        ],
        seen,
        "the loop wants only the album the acquisition read shows searching",
    );
}

async fn gate_reads(shape: Shape) -> GateReads {
    let TestStorage { storage, dir: _dir } = storage().await;
    let released = if shape == Shape::FutureDated {
        at(FUTURE)
    } else {
        at(100)
    };
    let (_artist_id, album_id, tracks) =
        seed_artist_album_tracks_released(&storage, 2, Some(released)).await;
    file_track(&storage, tracks[0], "01 Track 1.flac").await;
    match shape {
        Shape::AllFiled => file_track(&storage, tracks[1], "02 Track 2.flac").await,
        Shape::OnlyOptionalMissing => {
            storage
                .tracks()
                .mark_edition_extras(album_id, &[tracks[1]], at(6_000))
                .await
                .expect("mark optional");
        }
        Shape::Unmonitored => {
            storage
                .albums()
                .set_monitored(album_id, false)
                .await
                .expect("unmonitor");
        }
        Shape::OneMissing | Shape::FutureDated => {}
    }
    let loop_wants = album_is_wanted(&storage, album_id, Timestamp::now())
        .await
        .expect("wanted check");
    let view = album_acquisition(
        State(storage.clone()),
        State(EventHub::new()),
        State(AdapterCache::default()),
        Path(album_id),
    )
    .await
    .expect("acquisition read")
    .0;
    storage.close().await;
    GateReads {
        loop_wants,
        verdict: view.verdict,
    }
}

async fn file_track(storage: &Storage, track_id: i64, name: &str) {
    storage
        .track_files()
        .insert(&test_util::track_file(
            track_id,
            format!("/music/Pink Floyd/Animals/{name}"),
            30_000_000,
            Some(QualityTier::Flac),
            None,
            at(5_000),
        ))
        .await
        .expect("track file");
}
