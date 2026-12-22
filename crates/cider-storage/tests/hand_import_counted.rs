#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeSet;

use cider_core::{
    GrabStatus, GrabTargetKind, MediaType, ProfileLanguage, QualityProfile, QualityTier,
    ReleaseType,
};
use cider_storage::repo::{NewAlbum, NewArtist};
use cider_storage::test_util::{TestStorage, at, storage};
use cider_storage::{GrabTarget, GrabbedBy, NewGrab, NewQualityProfile, NewRootFolder, Storage};

async fn album_in_library(storage: &Storage) -> i64 {
    let root = storage
        .root_folders()
        .create(&NewRootFolder {
            path: "/data/music".to_owned(),
            media_type: MediaType::Music,
            created_at: at(1),
        })
        .await
        .expect("root")
        .id;
    let quality = storage
        .quality_profiles()
        .create(&NewQualityProfile {
            profile: QualityProfile {
                name: "FLAC".to_owned(),
                media_type: MediaType::Music,
                allowed: BTreeSet::from([QualityTier::Flac]),
                preferred_order: vec![QualityTier::Flac],
                upgrade_allowed: true,
                cutoff: QualityTier::Flac,
                language: ProfileLanguage::Any,
            },
            created_at: at(1),
        })
        .await
        .expect("profile")
        .id;
    let metadata = storage
        .metadata_profiles()
        .list()
        .await
        .expect("metadata profiles")
        .first()
        .expect("seeded metadata profile")
        .id;
    let artist = storage
        .artists()
        .create(&NewArtist {
            mb_id: None,
            name: "Pink Floyd".to_owned(),
            sort_name: "Pink Floyd".to_owned(),
            country: None,
            genres: Vec::new(),
            metadata_profile_id: metadata,
            quality_profile_id: quality,
            root_folder_id: root,
            path: None,
            added_at: at(1),
        })
        .await
        .expect("artist");
    let album = storage
        .albums()
        .create(&NewAlbum {
            artist_id: artist.id,
            mb_id: None,
            title: "Animals".to_owned(),
            release_type: ReleaseType::Album,
            released_at: Some(at(1)),
            monitored: true,
        })
        .await
        .expect("album");
    album.id
}

#[tokio::test]
async fn a_hand_import_of_a_held_download_is_counted_in_the_imported_total() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = album_in_library(&storage).await;
    let grab = storage
        .grab_history()
        .insert(&NewGrab {
            release_id: "rid-animals".to_owned(),
            title: "Animals.FLAC".to_owned(),
            indexer: Some("indexer".to_owned()),
            download_client: 1,
            external_id: Some("slsk://peer/Animals".to_owned()),
            target: None,
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Album,
                id: album_id,
            }),
            by: GrabbedBy::Cider,
            status: GrabStatus::Grabbed,
            grabbed_at: 10,
        })
        .await
        .expect("grab")
        .id;
    // The music loop retires the zero-progress download and holds it; the
    // operator then imports it by hand (music::manual_import::settle_grab).
    storage
        .grab_history()
        .fail_by_id(grab, "a download brought nothing new", 100)
        .await
        .expect("retire");
    storage
        .grab_history()
        .mark_imported_by_hand(grab, 200)
        .await
        .expect("import by hand");

    let totals = storage
        .grab_history()
        .outcomes_since(0)
        .await
        .expect("outcomes");
    assert_eq!(
        1,
        totals.typed().imported,
        "the 30-day imported total counts the hand import"
    );
}
