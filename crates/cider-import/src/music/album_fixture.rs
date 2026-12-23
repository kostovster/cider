use std::collections::BTreeSet;

use cider_core::{MediaType, ProfileLanguage, QualityProfile, QualityTier, ReleaseType};
use cider_storage::test_util::at;
use cider_storage::{NewAlbum, NewArtist, NewQualityProfile, NewRootFolder, NewTrack, Storage};

// Seed an artist with one album of one track; return the album and track ids.
pub async fn seed_track(storage: &Storage) -> (i64, i64) {
    let root = storage
        .root_folders()
        .create(&NewRootFolder {
            path: "/music".to_owned(),
            media_type: MediaType::Music,
            created_at: at(1),
        })
        .await
        .expect("root");
    let profile = storage
        .quality_profiles()
        .create(&NewQualityProfile {
            profile: QualityProfile {
                name: "Lossless".to_owned(),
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
        .expect("profile");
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
            name: "Radiohead".to_owned(),
            sort_name: "Radiohead".to_owned(),
            country: None,
            genres: Vec::new(),
            metadata_profile_id,
            quality_profile_id: profile.id,
            root_folder_id: root.id,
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
            title: "OK Computer".to_owned(),
            release_type: ReleaseType::Album,
            released_at: None,
            monitored: true,
        })
        .await
        .expect("album");
    let track = storage
        .tracks()
        .create(&NewTrack {
            album_id: album.id,
            mb_id: None,
            disc_number: 1,
            track_number: 1,
            title: "Airbag".to_owned(),
            duration_ms: None,
        })
        .await
        .expect("track");
    (album.id, track.id)
}
