use std::path::Path;

use jiff::Timestamp;

use cider_core::{Album, MbId, MediaType, QualityProfile, ReleaseType, Track};
use cider_storage::test_util::{Placement, at, new_artist};
use cider_storage::{NewAlbum, NewArtist, NewTrack, Storage};

pub enum Profile {
    // The first music profile the migrations seed.
    Seeded,
    Own(QualityProfile),
}

// `list` orders by creation, so its first is not the profile marked default.
pub enum MetadataProfile {
    FirstListed,
    Default,
}

pub struct ArtistSpec<'spec> {
    pub root: &'spec Path,
    pub profile: Profile,
    pub metadata: MetadataProfile,
    pub name: &'spec str,
    pub sort_name: &'spec str,
    pub mb_id: Option<&'spec str>,
}

pub struct AlbumSpec<'spec> {
    pub title: &'spec str,
    pub mb_id: Option<&'spec str>,
    pub release_type: ReleaseType,
    pub released_at: Option<Timestamp>,
    pub monitored: bool,
    pub tracks: &'spec [TrackSpec<'spec>],
}

pub struct TrackSpec<'spec> {
    pub disc: u16,
    pub number: u16,
    pub title: &'spec str,
    pub length_ms: Option<i64>,
    pub recording: Option<&'spec str>,
}

pub struct SeededAlbum {
    pub album: Album,
    pub tracks: Vec<Track>,
}

// The root folder and an `Own` profile are stored at second 1, the artist at second 2.
pub async fn seed_artist(storage: &Storage, spec: ArtistSpec<'_>) -> i64 {
    let root = spec.root.to_string_lossy();
    let placement = match spec.profile {
        Profile::Seeded => Placement::on_seeded_profile(storage, MediaType::Music, &root).await,
        Profile::Own(profile) => Placement::seed(storage, &root, profile).await,
    };
    let metadata = match spec.metadata {
        MetadataProfile::FirstListed => {
            storage
                .metadata_profiles()
                .list()
                .await
                .expect("metadata profiles")
                .first()
                .expect("a seeded metadata profile")
                .id
        }
        MetadataProfile::Default => {
            storage
                .metadata_profiles()
                .default_profile()
                .await
                .expect("default metadata profile")
                .id
        }
    };
    storage
        .artists()
        .create(&NewArtist {
            mb_id: spec.mb_id.map(mbid),
            sort_name: spec.sort_name.to_owned(),
            added_at: at(2),
            ..new_artist(spec.name, placement, metadata)
        })
        .await
        .expect("artist")
        .id
}

pub async fn seed_album(storage: &Storage, artist_id: i64, spec: &AlbumSpec<'_>) -> SeededAlbum {
    let album = storage
        .albums()
        .create(&NewAlbum {
            artist_id,
            mb_id: spec.mb_id.map(mbid),
            title: spec.title.to_owned(),
            release_type: spec.release_type,
            released_at: spec.released_at,
            monitored: spec.monitored,
        })
        .await
        .expect("album");
    let mut tracks = Vec::with_capacity(spec.tracks.len());
    for track in spec.tracks {
        tracks.push(
            storage
                .tracks()
                .create(&NewTrack {
                    album_id: album.id,
                    mb_id: track.recording.map(mbid),
                    disc_number: track.disc,
                    track_number: track.number,
                    title: track.title.to_owned(),
                    duration_ms: track.length_ms,
                })
                .await
                .expect("track"),
        );
    }
    SeededAlbum { album, tracks }
}

fn mbid(raw: &str) -> MbId {
    MbId::try_from(raw).expect("mbid")
}
