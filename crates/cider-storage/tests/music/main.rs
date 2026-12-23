#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use cider_core::{
    Album, AlbumEdition, Artist, EditionExtra, FailureReason, GrabStatus, GrabTargetKind, MbId,
    MediaType, MetadataProfile, MetadataProfileKind, QualityProfile, QualityTier, ReleaseType,
    Track, TrackFile, TrackHistoryKind,
};
use cider_storage::repo::track_history::{FileNote, HistoryLine, OperatorDeletes};
use cider_storage::repo::{
    ActivityFilter, ActivityKind, ActivityKinds, AlbumCounts, AlbumFill, AlbumTrackFacets,
    AlbumUpdate, ArtistUpdate, ArtistWrite, DayOffset, EditionRewrite, EditionTrack, FileAdoption,
    FolderOwnFile, KeptTrack, NewAlbum, NewArtist, NewMetadataProfile, NewTrack, NewTrackFile,
    NewTrackHistory, PlannedTrack, RecordingFile, ShelfTotals, SourceTrack, StudioMonitoring,
    TrackUpdate,
};
use cider_storage::test_util::{self, Placement, TestStorage, at, grab_rows, storage};
use cider_storage::{
    AlbumEntry, AlbumFileCounts, AlbumMerge, AlbumTracks, BlocklistEntry, BlocklistKind,
    ConsecutiveFailures, CopySettled, Coverage, CoveredFile, EntryGrab, GrabRecord, GrabTarget,
    MatcherVersion, NewBlocklistEntry, NewGrab, NewGrabTrack, OnDelete, OneWorkPair, Reassignment,
    Rejection, Replacement, SettledUnit, Storage, StorageError,
};
use jiff::Timestamp;
use jiff::tz::{self, Offset};
use std::collections::{BTreeSet, HashMap, HashSet};

mod rejudged;

fn mbid(s: &str) -> MbId {
    MbId::try_from(s).expect("valid mbid")
}

// Metadata profiles are seeded by the migration, so the metadata-profile id is looked up there.
async fn artist_fixtures(storage: &Storage) -> (i64, i64, i64) {
    let placement = Placement::seed(
        storage,
        "/data/music",
        test_util::quality_profile(
            "Lossless",
            MediaType::Music,
            &[QualityTier::Flac],
            QualityTier::Flac,
        ),
    )
    .await;
    // The migrations seed four metadata profiles; pick the first as the FK
    // target rather than authoring one here.
    let metadata = storage
        .metadata_profiles()
        .list()
        .await
        .expect("metadata profiles")
        .first()
        .expect("a seeded metadata profile")
        .id;
    (
        placement.root_folder_id,
        placement.quality_profile_id,
        metadata,
    )
}

fn new_artist(mb: &str, name: &str, root: i64, quality: i64, metadata: i64) -> NewArtist {
    let placement = Placement {
        root_folder_id: root,
        quality_profile_id: quality,
    };
    NewArtist {
        mb_id: Some(mbid(mb)),
        path: Some(format!("/data/music/{name}")),
        added_at: at(2_000),
        ..test_util::new_artist(name, placement, metadata)
    }
}

async fn seed_artist(storage: &Storage, mb: &str, name: &str) -> i64 {
    let (root, quality, metadata) = artist_fixtures(storage).await;
    storage
        .artists()
        .create(&new_artist(mb, name, root, quality, metadata))
        .await
        .expect("create artist")
        .id
}

fn new_album(artist_id: i64, mb: &str, title: &str) -> NewAlbum {
    NewAlbum {
        artist_id,
        mb_id: Some(mbid(mb)),
        title: title.to_owned(),
        release_type: ReleaseType::Album,
        released_at: Some(at(1_000)),
        monitored: true,
    }
}

async fn seed_album(storage: &Storage, artist_id: i64, mb: &str, title: &str) -> i64 {
    storage
        .albums()
        .create(&new_album(artist_id, mb, title))
        .await
        .expect("create album")
        .id
}

fn new_track(album_id: i64, mb: Option<&str>, disc: u16, number: u16, title: &str) -> NewTrack {
    NewTrack {
        album_id,
        mb_id: mb.map(mbid),
        disc_number: disc,
        track_number: number,
        title: title.to_owned(),
        duration_ms: Some(261_000),
    }
}

const ARTIST_MB: &str = "b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d";
const ALBUM_MB: &str = "f22942a1-6f70-4f48-866e-238cb2308fbd";
const TRACK_MB: &str = "c5e2f0e7-7e2a-4b1e-9f1a-2c3d4e5f6a7b";
// A further MusicBrainz recording id for the track-refill repo tests.
const RECORDING_2: &str = "c5e2f0e7-7e2a-4b1e-9f1a-000000000002";

#[tokio::test]
async fn metadata_profile_create_round_trips_by_id() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.metadata_profiles();
    let created = repo
        .create(&NewMetadataProfile {
            name: "Singles Only".to_owned(),
            kind: MetadataProfileKind::Standard,
            allowed_release_types: vec![ReleaseType::Single],
            created_at: at(5),
        })
        .await
        .expect("create");
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(created, loaded);
}

#[tokio::test]
async fn metadata_profile_list_includes_the_four_seeds_plus_created() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.metadata_profiles();
    repo.create(&NewMetadataProfile {
        name: "Extra".to_owned(),
        kind: MetadataProfileKind::None,
        allowed_release_types: Vec::new(),
        created_at: at(5),
    })
    .await
    .expect("create");
    let all = repo.list().await.expect("list");
    assert_eq!(
        vec!["Standard", "None", "Compilations", "Albums only", "Extra"],
        all.iter()
            .map(|profile| profile.name.as_str())
            .collect::<Vec<_>>(),
        "the four seeded profiles, then the created one",
    );
}

#[tokio::test]
async fn the_default_metadata_profile_is_albums_only_and_a_created_one_never_is() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.metadata_profiles();
    let created = repo
        .create(&NewMetadataProfile {
            name: "Created first".to_owned(),
            kind: MetadataProfileKind::Standard,
            allowed_release_types: vec![ReleaseType::Album],
            created_at: at(0),
        })
        .await
        .expect("create");

    let default = repo.default_profile().await.expect("the default profile");

    // The ids are the database's: the seed's differs between instances.
    assert_eq!(
        (
            MetadataProfile {
                id: default.id,
                name: "Albums only".to_owned(),
                kind: MetadataProfileKind::AlbumsOnly,
                allowed_release_types: vec![ReleaseType::Album],
                is_default: true,
                created_at: at(0),
            },
            MetadataProfile {
                id: created.id,
                name: "Created first".to_owned(),
                kind: MetadataProfileKind::Standard,
                allowed_release_types: vec![ReleaseType::Album],
                is_default: false,
                created_at: at(0),
            },
        ),
        (default.clone(), created),
        "the seeded Albums only profile is the default, a created profile is not",
    );
    assert_eq!(
        Some(default.clone()),
        repo.by_id(default.id).await.expect("by_id"),
        "the default reads back by its id with its mark",
    );
}

#[tokio::test]
async fn metadata_profile_update_replaces_allowed_release_types() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.metadata_profiles();
    let created = repo
        .create(&NewMetadataProfile {
            name: "Editable".to_owned(),
            kind: MetadataProfileKind::Standard,
            allowed_release_types: vec![ReleaseType::Album],
            created_at: at(5),
        })
        .await
        .expect("create");
    let updated = repo
        .update(
            created.id,
            &MetadataProfile {
                allowed_release_types: vec![ReleaseType::Album, ReleaseType::Compilation],
                ..created.clone()
            },
        )
        .await
        .expect("update")
        .expect("some");
    assert_eq!(
        vec![ReleaseType::Album, ReleaseType::Compilation],
        updated.allowed_release_types,
    );
}

#[tokio::test]
async fn metadata_profile_delete_removes_the_row() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.metadata_profiles();
    let created = repo
        .create(&NewMetadataProfile {
            name: "Doomed".to_owned(),
            kind: MetadataProfileKind::None,
            allowed_release_types: Vec::new(),
            created_at: at(5),
        })
        .await
        .expect("create");
    repo.delete(created.id).await.expect("delete");
    assert_eq!(None, repo.by_id(created.id).await.expect("by_id"));
}

#[tokio::test]
async fn artist_create_round_trips_every_field_by_id() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, quality, metadata) = artist_fixtures(&storage).await;
    let repo = storage.artists();
    let created = repo
        .create(&new_artist(ARTIST_MB, "Radiohead", root, quality, metadata))
        .await
        .expect("create");
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(created, loaded);
    assert_eq!("Radiohead", loaded.name);
    assert_eq!(Some(mbid(ARTIST_MB)), loaded.mb_id);
    assert_eq!(metadata, loaded.metadata_profile_id);
    assert_eq!(quality, loaded.quality_profile_id);
    assert_eq!(root, loaded.root_folder_id);
    assert_eq!(None, loaded.last_search_at);
    assert_eq!(
        None, loaded.country,
        "no country supplied round-trips as NULL"
    );
    // derived-monitored: an artist is monitored iff any album is; seed one and re-load.
    storage
        .albums()
        .create(&NewAlbum {
            artist_id: created.id,
            mb_id: None,
            title: "Album".to_owned(),
            release_type: ReleaseType::Album,
            released_at: None,
            monitored: true,
        })
        .await
        .expect("album");
    let reloaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert!(reloaded.monitored);
}

#[tokio::test]
async fn artist_create_persists_country_round_trip() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, quality, metadata) = artist_fixtures(&storage).await;
    let repo = storage.artists();
    let created = repo
        .create(&NewArtist {
            country: Some("GB".to_owned()),
            ..new_artist(ARTIST_MB, "Radiohead", root, quality, metadata)
        })
        .await
        .expect("create");
    assert_eq!(Some("GB".to_owned()), created.country);
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(Some("GB".to_owned()), loaded.country);
}

#[tokio::test]
async fn artist_create_persists_genres_round_trip() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, quality, metadata) = artist_fixtures(&storage).await;
    let repo = storage.artists();
    let genres = vec!["alternative rock".to_owned(), "art rock".to_owned()];
    let created = repo
        .create(&NewArtist {
            genres: genres.clone(),
            ..new_artist(ARTIST_MB, "Radiohead", root, quality, metadata)
        })
        .await
        .expect("create");
    assert_eq!(genres, created.genres);
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(
        genres, loaded.genres,
        "genres round-trip through the JSON column"
    );
}

#[tokio::test]
async fn artist_create_defaults_absent_genres_to_empty() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, quality, metadata) = artist_fixtures(&storage).await;
    let repo = storage.artists();
    let created = repo
        .create(&new_artist(ARTIST_MB, "Radiohead", root, quality, metadata))
        .await
        .expect("create");
    assert!(
        created.genres.is_empty(),
        "no genres supplied round-trips as []"
    );
}

#[tokio::test]
async fn artist_by_mb_id_finds_the_artist() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let id = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let repo = storage.artists();
    let loaded = repo
        .by_mb_id(&mbid(ARTIST_MB))
        .await
        .expect("by_mb_id")
        .expect("some");
    assert_eq!(id, loaded.id);
    assert_eq!(
        None,
        repo.by_mb_id(&mbid("00000000-0000-4000-8000-000000000000"))
            .await
            .expect("absent"),
    );
}

#[tokio::test]
async fn artist_duplicate_mb_id_is_rejected() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, quality, metadata) = artist_fixtures(&storage).await;
    let repo = storage.artists();
    repo.create(&new_artist(ARTIST_MB, "Radiohead", root, quality, metadata))
        .await
        .expect("first");
    let err = repo
        .create(&new_artist(ARTIST_MB, "Dup", root, quality, metadata))
        .await;
    assert!(err.is_err(), "UNIQUE mb_id must reject a duplicate artist");
}

#[tokio::test]
async fn artist_create_with_unknown_root_folder_violates_fk() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (_root, quality, metadata) = artist_fixtures(&storage).await;
    let err = storage
        .artists()
        .create(&new_artist(ARTIST_MB, "Orphan", 9_999, quality, metadata))
        .await;
    assert!(err.is_err(), "unknown root_folder_id must violate the FK");
}

#[tokio::test]
async fn artist_list_monitored_excludes_unmonitored() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, quality, metadata) = artist_fixtures(&storage).await;
    let repo = storage.artists();
    let watched = repo
        .create(&new_artist(ARTIST_MB, "Watched", root, quality, metadata))
        .await
        .expect("watched");
    // derived-monitored: "Watched" gets a monitored album; "Unwatched" gets none,
    // so only the former counts as monitored.
    storage
        .albums()
        .create(&NewAlbum {
            artist_id: watched.id,
            mb_id: None,
            title: "Album".to_owned(),
            release_type: ReleaseType::Album,
            released_at: None,
            monitored: true,
        })
        .await
        .expect("album");
    repo.create(&new_artist(ALBUM_MB, "Unwatched", root, quality, metadata))
        .await
        .expect("unwatched");
    let monitored = repo.list_monitored().await.expect("list_monitored");
    assert_eq!(
        1,
        monitored.len(),
        "only the monitored artist is a candidate"
    );
    assert_eq!("Watched", monitored[0].name);
}

#[tokio::test]
async fn artist_list_returns_every_artist() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, quality, metadata) = artist_fixtures(&storage).await;
    let repo = storage.artists();
    repo.create(&new_artist(ARTIST_MB, "A", root, quality, metadata))
        .await
        .expect("a");
    repo.create(&new_artist(ALBUM_MB, "B", root, quality, metadata))
        .await
        .expect("b");
    assert_eq!(2, repo.list().await.expect("list").len());
}

#[tokio::test]
async fn discography_due_lists_every_artist_unchecked_then_longest_unchecked() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, quality, metadata) = artist_fixtures(&storage).await;
    let repo = storage.artists();
    let mut ids = Vec::new();
    for (index, (mb, name)) in [
        (ARTIST_MB, "Never"),
        ("a0000000-0000-4000-8000-0000000000a2", "Recent"),
        ("a0000000-0000-4000-8000-0000000000a3", "Old"),
        ("a0000000-0000-4000-8000-0000000000a4", "No monitored album"),
    ]
    .into_iter()
    .enumerate()
    {
        let id = repo
            .create(&new_artist(mb, name, root, quality, metadata))
            .await
            .expect("artist")
            .id;
        storage
            .albums()
            .create(&NewAlbum {
                monitored: index < 3,
                ..new_album(
                    id,
                    &format!("b0000000-0000-4000-8000-00000000000{index}"),
                    name,
                )
            })
            .await
            .expect("album");
        ids.push(id);
    }
    repo.mark_discography_checked(ids[1], at(5_000))
        .await
        .expect("stamp recent");
    repo.mark_discography_checked(ids[2], at(1_000))
        .await
        .expect("stamp old");

    let due = |limit| {
        let repo = storage.artists();
        async move {
            repo.discography_due(at(3_000), limit)
                .await
                .expect("due")
                .into_iter()
                .map(|artist| artist.id)
                .collect::<Vec<_>>()
        }
    };

    assert_eq!(
        (vec![ids[0], ids[3], ids[2]], vec![ids[0]]),
        (due(5).await, due(1).await),
        "the never-checked artists first, the one with no monitored album among them, then \
         the one checked before the cutoff; never past the limit",
    );
}

#[tokio::test]
async fn an_artist_on_none_with_no_monitored_album_is_due() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist_on(&storage, "None").await;

    let due: Vec<(i64, i64)> = storage
        .artists()
        .discography_due(at(3_000), 10)
        .await
        .expect("due")
        .into_iter()
        .map(|artist| (artist.id, artist.metadata_profile_id))
        .collect();

    assert_eq!(
        vec![(artist_id, profile_id(&storage, "None").await)],
        due,
        "an artist on None, none of whose albums is monitored, is re-checked",
    );
}

#[tokio::test]
async fn artist_update_patches_monitored_and_profiles() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, quality, metadata) = artist_fixtures(&storage).await;
    let other_quality = test_util::seed_quality_profile(
        &storage,
        QualityProfile {
            upgrade_allowed: false,
            ..test_util::quality_profile(
                "MP3",
                MediaType::Music,
                &[QualityTier::Mp3_320],
                QualityTier::Mp3_320,
            )
        },
    )
    .await;
    let repo = storage.artists();
    let created = repo
        .create(&new_artist(ARTIST_MB, "Radiohead", root, quality, metadata))
        .await
        .expect("create");
    // derived-monitored: seed a monitored album so the artist starts monitored and
    // the later flip to false is observable.
    storage
        .albums()
        .create(&NewAlbum {
            artist_id: created.id,
            mb_id: None,
            title: "Album".to_owned(),
            release_type: ReleaseType::Album,
            released_at: None,
            monitored: true,
        })
        .await
        .expect("album");
    let updated = repo
        .update(
            created.id,
            &ArtistUpdate {
                quality_profile_id: Some(other_quality),
                ..ArtistUpdate::default()
            },
        )
        .await
        .expect("update");
    let updated = applied(updated);
    assert_eq!(other_quality, updated.quality_profile_id);
    // Untouched fields preserved.
    assert_eq!(created.mb_id, updated.mb_id);
    assert_eq!(created.root_folder_id, updated.root_folder_id);
    // monitored is now derived; drive it through the album fan-out and confirm.
    let unmonitored = storage
        .artists()
        .update(created.id, &monitoring(false))
        .await
        .expect("unmonitor");
    assert!(!applied(unmonitored).monitored);
}

fn applied(write: Option<ArtistWrite>) -> Artist {
    match write {
        Some(ArtistWrite::Applied(artist)) => *artist,
        other => panic!("the artist write was applied, got {other:?}"),
    }
}

fn monitoring(monitored: bool) -> ArtistUpdate {
    ArtistUpdate {
        monitored: Some(monitored),
        ..ArtistUpdate::default()
    }
}

async fn profile_id(storage: &Storage, name: &str) -> i64 {
    storage
        .metadata_profiles()
        .list()
        .await
        .expect("metadata profiles")
        .into_iter()
        .find(|profile| profile.name == name)
        .expect("the seeded profile")
        .id
}

async fn seed_artist_on(storage: &Storage, profile: &str) -> i64 {
    let (root, quality, _) = artist_fixtures(storage).await;
    let artist_id = storage
        .artists()
        .create(&new_artist(
            ARTIST_MB,
            "Radiohead",
            root,
            quality,
            profile_id(storage, profile).await,
        ))
        .await
        .expect("artist")
        .id;
    for (index, release_type) in ReleaseType::ALL.into_iter().enumerate() {
        storage
            .albums()
            .create(&NewAlbum {
                artist_id,
                mb_id: None,
                title: format!("Release {index}"),
                release_type,
                released_at: None,
                monitored: false,
            })
            .await
            .expect("album");
    }
    artist_id
}

async fn monitored_types(storage: &Storage, artist_id: i64) -> Vec<ReleaseType> {
    let mut types: Vec<ReleaseType> = storage
        .albums()
        .by_artist(artist_id)
        .await
        .expect("albums")
        .into_iter()
        .filter(|album| album.monitored)
        .map(|album| album.release_type)
        .collect();
    types.sort();
    types
}

#[tokio::test]
async fn monitoring_an_artist_monitors_only_the_types_its_profile_allows() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist_on(&storage, "Standard").await;

    let on = storage
        .artists()
        .update(artist_id, &monitoring(true))
        .await
        .expect("monitor");

    assert_eq!(
        (
            true,
            vec![
                ReleaseType::Album,
                ReleaseType::Ep,
                ReleaseType::Live,
                ReleaseType::Soundtrack,
            ],
        ),
        (
            applied(on).monitored,
            monitored_types(&storage, artist_id).await
        ),
        "monitoring an artist on Standard monitors its albums, EPs, live records and \
         soundtracks, and leaves its singles, compilations and other releases unmonitored",
    );
}

#[tokio::test]
async fn unmonitoring_an_artist_unmonitors_every_album() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist_on(&storage, "Albums only").await;
    for album in storage.albums().by_artist(artist_id).await.expect("albums") {
        storage
            .albums()
            .set_monitored(album.id, true)
            .await
            .expect("monitor the album by hand");
    }

    let off = storage
        .artists()
        .update(artist_id, &monitoring(false))
        .await
        .expect("unmonitor");

    assert_eq!(
        (false, Vec::<ReleaseType>::new()),
        (
            applied(off).monitored,
            monitored_types(&storage, artist_id).await
        ),
        "unmonitoring an artist unmonitors every album, whatever its type",
    );
}

#[tokio::test]
async fn monitoring_an_artist_whose_profile_allows_none_of_its_albums_is_refused() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist_on(&storage, "None").await;

    let refused = storage
        .artists()
        .update(artist_id, &monitoring(true))
        .await
        .expect("monitor");

    assert_eq!(
        (
            Some(ArtistWrite::ProfileAllowsNone("None".to_owned())),
            Vec::<ReleaseType>::new()
        ),
        (refused, monitored_types(&storage, artist_id).await),
        "an artist on None is refused, naming its profile, and no album is monitored",
    );
}

const LISTED_RG: &str = "c0000000-0000-4000-8000-000000000001";
const LEFT_OUT_RG: &str = "c0000000-0000-4000-8000-000000000002";

// An artist on Albums only holding two unmonitored albums.
async fn seed_artist_with_two_albums(storage: &Storage) -> i64 {
    let (root, quality, _) = artist_fixtures(storage).await;
    let artist_id = storage
        .artists()
        .create(&new_artist(
            ARTIST_MB,
            "Linkin Park",
            root,
            quality,
            profile_id(storage, "Albums only").await,
        ))
        .await
        .expect("artist")
        .id;
    for (mb, title) in [(LISTED_RG, "Meteora"), (LEFT_OUT_RG, "Reliving Things")] {
        storage
            .albums()
            .create(&NewAlbum {
                monitored: false,
                ..new_album(artist_id, mb, title)
            })
            .await
            .expect("album");
    }
    artist_id
}

async fn monitored_release_groups(storage: &Storage, artist_id: i64) -> Vec<String> {
    let mut groups: Vec<String> = storage
        .albums()
        .by_artist(artist_id)
        .await
        .expect("albums")
        .into_iter()
        .filter(|album| album.monitored)
        .filter_map(|album| album.mb_id.map(|mb_id| mb_id.as_str().to_owned()))
        .collect();
    groups.sort();
    groups
}

#[tokio::test]
async fn monitoring_an_artist_skips_an_album_its_discography_leaves_out() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist_with_two_albums(&storage).await;
    let albums = storage.albums();
    let noted = albums
        .note_discography(artist_id, &[mbid(LISTED_RG)])
        .await
        .expect("note the discography");
    let noted_again = albums
        .note_discography(artist_id, &[mbid(LISTED_RG)])
        .await
        .expect("note the discography again");

    let on = storage
        .artists()
        .update(artist_id, &monitoring(true))
        .await
        .expect("monitor");

    assert_eq!(
        (1, 0, true, vec![LISTED_RG.to_owned()]),
        (
            noted,
            noted_again,
            applied(on).monitored,
            monitored_release_groups(&storage, artist_id).await
        ),
        "the note changes the one album the discography leaves out, a second note changes \
         nothing, and monitoring the artist monitors the listed album alone",
    );
}

#[tokio::test]
async fn an_album_the_discography_lists_again_is_monitored_with_its_artist() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist_with_two_albums(&storage).await;
    let albums = storage.albums();
    albums
        .note_discography(artist_id, &[mbid(LISTED_RG)])
        .await
        .expect("note the discography");
    let listed_again = albums
        .note_discography(artist_id, &[mbid(LISTED_RG), mbid(LEFT_OUT_RG)])
        .await
        .expect("note the discography again");

    storage
        .artists()
        .update(artist_id, &monitoring(true))
        .await
        .expect("monitor");

    assert_eq!(
        (1, vec![LISTED_RG.to_owned(), LEFT_OUT_RG.to_owned()]),
        (
            listed_again,
            monitored_release_groups(&storage, artist_id).await
        ),
        "an album the discography lists again is marked listed and monitored with its artist",
    );
}

#[tokio::test]
async fn monitoring_an_artist_whose_allowed_albums_are_all_left_out_is_refused() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist_with_two_albums(&storage).await;
    storage
        .albums()
        .note_discography(artist_id, &[])
        .await
        .expect("note an empty discography");

    let refused = storage
        .artists()
        .update(artist_id, &monitoring(true))
        .await
        .expect("monitor");

    assert_eq!(
        (
            Some(ArtistWrite::ProfileAllowsNone("Albums only".to_owned())),
            Vec::<String>::new()
        ),
        (refused, monitored_release_groups(&storage, artist_id).await),
        "an artist whose every album its profile allows is left out is refused, naming its \
         profile, and no album is monitored",
    );
}

#[tokio::test]
async fn an_update_naming_a_profile_and_monitoring_applies_the_profile_first() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist_on(&storage, "None").await;
    let albums_only = profile_id(&storage, "Albums only").await;

    let write = storage
        .artists()
        .update(
            artist_id,
            &ArtistUpdate {
                monitored: Some(true),
                metadata_profile_id: Some(albums_only),
                ..ArtistUpdate::default()
            },
        )
        .await
        .expect("update");

    let artist = applied(write);
    assert_eq!(
        (albums_only, true, vec![ReleaseType::Album]),
        (
            artist.metadata_profile_id,
            artist.monitored,
            monitored_types(&storage, artist_id).await
        ),
        "the artist moves to Albums only and then monitors its album alone",
    );
}

#[tokio::test]
async fn a_refused_update_writes_neither_the_profile_nor_the_albums() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist_on(&storage, "Albums only").await;
    let none = profile_id(&storage, "None").await;
    let albums_only = profile_id(&storage, "Albums only").await;

    let write = storage
        .artists()
        .update(
            artist_id,
            &ArtistUpdate {
                monitored: Some(true),
                metadata_profile_id: Some(none),
                ..ArtistUpdate::default()
            },
        )
        .await
        .expect("update");
    let stored = storage
        .artists()
        .by_id(artist_id)
        .await
        .expect("by_id")
        .expect("the artist");

    assert_eq!(
        (
            Some(ArtistWrite::ProfileAllowsNone("None".to_owned())),
            albums_only,
            Vec::<ReleaseType>::new(),
        ),
        (
            write,
            stored.metadata_profile_id,
            monitored_types(&storage, artist_id).await
        ),
        "the refusal names the profile asked for and rolls the profile change back with it",
    );
}

#[tokio::test]
async fn artist_update_missing_row_returns_none() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let result = storage
        .artists()
        .update(9_999, &ArtistUpdate::default())
        .await
        .expect("update");
    assert_eq!(None, result);
}

#[tokio::test]
async fn artist_delete_removes_the_row() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let id = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let repo = storage.artists();
    repo.delete(id).await.expect("delete");
    assert_eq!(None, repo.by_id(id).await.expect("by_id"));
}

// Mirrors `set_series_monitored_missing_row_returns_none`: setting monitored on a
// non-existent artist is `None` (the route maps it to 404), not an error.
#[tokio::test]
async fn monitoring_a_missing_artist_returns_none() {
    let TestStorage { storage, dir: _dir } = storage().await;
    assert_eq!(
        None,
        storage
            .artists()
            .update(9_999, &monitoring(true))
            .await
            .expect("set"),
    );
}

// Mirrors `set_series_monitored_true_on_a_childless_show_stays_unmonitored`: an
// artist with no albums cannot be monitored — there is nothing to flip, so the
// derived flag stays false after a `true` request.
#[tokio::test]
async fn monitoring_a_childless_artist_leaves_it_unmonitored() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let id = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let after = storage
        .artists()
        .update(id, &monitoring(true))
        .await
        .expect("set");
    assert!(
        !applied(after).monitored,
        "an artist with no albums cannot be monitored — nothing to flip",
    );
}

#[tokio::test]
async fn album_create_round_trips_by_id() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let repo = storage.albums();
    let created = repo
        .create(&new_album(artist_id, ALBUM_MB, "OK Computer"))
        .await
        .expect("create");
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(created, loaded);
    assert_eq!("OK Computer", loaded.title);
    assert_eq!(ReleaseType::Album, loaded.release_type);
    assert_eq!(Some(mbid(ALBUM_MB)), loaded.mb_id);
}

#[tokio::test]
async fn album_mark_searched_stamps_only_that_album() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let searched = seed_album(&storage, artist_id, ALBUM_MB, "OK Computer").await;
    let other = seed_album(&storage, artist_id, ALBUM_MB_2, "Kid A").await;
    let repo = storage.albums();

    repo.mark_searched(searched, at(5_000))
        .await
        .expect("mark searched");

    assert_eq!(
        (
            HashMap::from([(searched, at(5_000))]),
            Some(at(5_000)),
            None,
        ),
        (
            repo.last_searched(artist_id).await.expect("last searched"),
            repo.last_search_at(searched).await.expect("searched album"),
            repo.last_search_at(other).await.expect("other album"),
        ),
    );
}

#[tokio::test]
async fn album_by_mb_id_finds_the_album() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let repo = storage.albums();
    let created = repo
        .create(&new_album(artist_id, ALBUM_MB, "OK Computer"))
        .await
        .expect("create");
    let loaded = repo
        .by_mb_id(&mbid(ALBUM_MB))
        .await
        .expect("by_mb_id")
        .expect("some");
    assert_eq!(created.id, loaded.id);
}

#[tokio::test]
async fn album_duplicate_mb_id_is_rejected() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let repo = storage.albums();
    repo.create(&new_album(artist_id, ALBUM_MB, "OK Computer"))
        .await
        .expect("first");
    let err = repo.create(&new_album(artist_id, ALBUM_MB, "Kid A")).await;
    assert!(err.is_err(), "UNIQUE mb_id must reject a duplicate album");
}

#[tokio::test]
async fn album_by_artist_lists_the_artists_albums() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let repo = storage.albums();
    repo.create(&new_album(artist_id, ALBUM_MB, "OK Computer"))
        .await
        .expect("ok computer");
    repo.create(&new_album(artist_id, TRACK_MB, "Kid A"))
        .await
        .expect("kid a");
    let listed = repo.by_artist(artist_id).await.expect("by_artist");
    assert_eq!(2, listed.len());
}

#[tokio::test]
async fn album_create_with_unknown_artist_violates_fk() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let err = storage
        .albums()
        .create(&new_album(9_999, ALBUM_MB, "Orphan"))
        .await;
    assert!(err.is_err(), "unknown artist_id must violate the FK");
}

#[tokio::test]
async fn album_update_patches_monitored() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let repo = storage.albums();
    let created = repo
        .create(&new_album(artist_id, ALBUM_MB, "OK Computer"))
        .await
        .expect("create");
    let updated = repo
        .update(
            created.id,
            &AlbumUpdate {
                monitored: Some(false),
                ..AlbumUpdate::default()
            },
        )
        .await
        .expect("update")
        .expect("some");
    assert!(!updated.monitored);
    assert_eq!(created.title, updated.title);
}

#[tokio::test]
async fn album_set_monitored_flips_only_the_flag() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let repo = storage.albums();
    let created = repo
        .create(&new_album(artist_id, ALBUM_MB, "OK Computer"))
        .await
        .expect("create");

    let found = repo.set_monitored(created.id, false).await.expect("set");

    let expected = Album {
        monitored: false,
        ..created.clone()
    };
    assert_eq!(
        (true, Some(expected)),
        (found, repo.by_id(created.id).await.expect("by_id")),
    );
}

#[tokio::test]
async fn album_set_monitored_to_the_stored_value_reports_no_flip() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let repo = storage.albums();
    let created = repo
        .create(&new_album(artist_id, ALBUM_MB, "OK Computer"))
        .await
        .expect("create");

    assert!(
        !repo
            .set_monitored(created.id, created.monitored)
            .await
            .expect("set"),
        "writing the flag the album already holds is not a flip",
    );
}

#[tokio::test]
async fn album_set_monitored_on_a_missing_row_reports_no_row() {
    let TestStorage { storage, dir: _dir } = storage().await;
    assert!(
        !storage
            .albums()
            .set_monitored(9_999, false)
            .await
            .expect("set"),
    );
}

#[tokio::test]
async fn album_delete_removes_the_row() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let repo = storage.albums();
    let created = repo
        .create(&new_album(artist_id, ALBUM_MB, "OK Computer"))
        .await
        .expect("create");
    repo.delete(created.id).await.expect("delete");
    assert_eq!(None, repo.by_id(created.id).await.expect("by_id"));
}

// Two more release-group ids for the title-delete tests' extra albums.
const SECOND_ALBUM_MB: &str = "1dc4c347-a1db-32aa-b14f-bc9cc507b843";
const SECOND_ARTIST_MB: &str = "6e3c1a6d-6b9f-4a59-9b0a-3f0c2f1d4e02";
const THIRD_ALBUM_MB: &str = "b1392450-e666-3926-a536-22c65f834433";

const fn album_target(id: i64) -> GrabTarget {
    GrabTarget {
        kind: GrabTargetKind::Album,
        id,
    }
}

// An artist holding two albums, another artist holding one; each album has grab rows, as does a movie sharing the first album's id.
struct MusicGrabLibrary {
    doomed_artist: i64,
    doomed_albums: [i64; 2],
    rows: grab_rows::GrabRows,
}

async fn music_grab_library(storage: &Storage) -> MusicGrabLibrary {
    let (root, quality, metadata) = artist_fixtures(storage).await;
    let artists = storage.artists();
    let doomed_artist = artists
        .create(&new_artist(ARTIST_MB, "Radiohead", root, quality, metadata))
        .await
        .expect("the deleted artist")
        .id;
    let bystander_artist = artists
        .create(&new_artist(ALBUM_MB, "Portishead", root, quality, metadata))
        .await
        .expect("the bystander artist")
        .id;
    let first = seed_album(storage, doomed_artist, ALBUM_MB, "OK Computer").await;
    let second = seed_album(storage, doomed_artist, SECOND_ALBUM_MB, "Kid A").await;
    let bystander = seed_album(storage, bystander_artist, THIRD_ALBUM_MB, "Dummy").await;
    let rows = grab_rows::seed(
        storage,
        &[
            album_target(first),
            album_target(second),
            album_target(bystander),
            GrabTarget {
                kind: GrabTargetKind::Movie,
                id: first,
            },
        ],
    )
    .await;
    MusicGrabLibrary {
        doomed_artist,
        doomed_albums: [first, second],
        rows,
    }
}

#[tokio::test]
async fn an_artist_delete_that_fails_leaves_its_albums_grab_rows_as_they_were() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let library = music_grab_library(&storage).await;
    grab_rows::arm_delete_fault(&storage, "artists").await;
    let failed = storage
        .artists()
        .delete(library.doomed_artist)
        .await
        .is_err();
    let after_failure = grab_rows::read_back(&storage).await;
    grab_rows::clear_delete_fault(&storage, "artists").await;

    storage
        .artists()
        .delete(library.doomed_artist)
        .await
        .expect("the retried delete");

    assert_eq!(
        (
            true,
            library.rows.clone(),
            grab_rows::after_delete(library.rows, &library.doomed_albums.map(album_target)),
        ),
        (failed, after_failure, grab_rows::read_back(&storage).await),
        "an artist delete whose row delete fails retires and detaches nothing, in one \
         transaction with the delete; the retry does both",
    );
}

#[tokio::test]
async fn an_album_delete_that_fails_leaves_its_grab_rows_as_they_were() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let library = music_grab_library(&storage).await;
    let [doomed, _sibling] = library.doomed_albums;
    grab_rows::arm_delete_fault(&storage, "albums").await;
    let failed = storage.albums().delete(doomed).await.is_err();
    let after_failure = grab_rows::read_back(&storage).await;
    grab_rows::clear_delete_fault(&storage, "albums").await;

    storage
        .albums()
        .delete(doomed)
        .await
        .expect("the retried delete");

    assert_eq!(
        (
            true,
            library.rows.clone(),
            grab_rows::after_delete(library.rows, &[album_target(doomed)]),
        ),
        (failed, after_failure, grab_rows::read_back(&storage).await),
        "an album delete whose row delete fails retires and detaches nothing, in one \
         transaction with the delete; the retry does both",
    );
}

#[tokio::test]
async fn an_operator_album_delete_remembers_its_release_group_for_its_artist() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, quality, metadata) = artist_fixtures(&storage).await;
    let artist = storage
        .artists()
        .create(&new_artist(
            ARTIST_MB,
            "Pink Floyd",
            root,
            quality,
            metadata,
        ))
        .await
        .expect("artist")
        .id;
    let other = storage
        .artists()
        .create(&new_artist(
            SECOND_ARTIST_MB,
            "Gong",
            root,
            quality,
            metadata,
        ))
        .await
        .expect("other artist")
        .id;
    let animals = seed_album(&storage, artist, ALBUM_MB, "Animals").await;
    let untagged = storage
        .albums()
        .create(&NewAlbum {
            mb_id: None,
            ..new_album(artist, ALBUM_MB, "Untagged")
        })
        .await
        .expect("an album without a release group")
        .id;
    let meddle = seed_album(&storage, artist, SECOND_ALBUM_MB, "Meddle").await;
    let theirs = seed_album(&storage, other, THIRD_ALBUM_MB, "Camembert").await;
    for album in [animals, untagged, meddle, theirs] {
        storage
            .albums()
            .delete_by_operator(album)
            .await
            .expect("delete");
    }
    let again = seed_album(&storage, artist, ALBUM_MB, "Animals").await;
    storage
        .albums()
        .delete_by_operator(again)
        .await
        .expect("a second delete of the same release group");

    assert_eq!(
        (
            vec![mbid(SECOND_ALBUM_MB), mbid(ALBUM_MB)],
            vec![mbid(THIRD_ALBUM_MB)],
        ),
        (
            storage
                .albums()
                .deleted_release_groups(artist)
                .await
                .expect("the artist's deleted groups"),
            storage
                .albums()
                .deleted_release_groups(other)
                .await
                .expect("the other artist's deleted groups"),
        ),
        "each artist remembers the release groups of the albums the operator deleted once; \
         an album without one leaves nothing",
    );
}

#[tokio::test]
async fn a_plain_album_delete_remembers_no_release_group() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Pink Floyd").await;
    let animals = seed_album(&storage, artist, ALBUM_MB, "Animals").await;

    storage
        .albums()
        .delete(animals)
        .await
        .expect("a delete undoing an adoption's add");

    assert_eq!(
        (None, Vec::<MbId>::new()),
        (
            storage
                .albums()
                .by_id(animals)
                .await
                .expect("by_id")
                .map(|album| album.id),
            storage
                .albums()
                .deleted_release_groups(artist)
                .await
                .expect("the artist's deleted groups"),
        ),
        "a plain delete removes the album and records nothing of its release group",
    );
}

#[tokio::test]
async fn an_album_delete_that_fails_remembers_no_release_group() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Pink Floyd").await;
    let animals = seed_album(&storage, artist, ALBUM_MB, "Animals").await;
    grab_rows::arm_delete_fault(&storage, "albums").await;

    let failed = storage.albums().delete_by_operator(animals).await.is_err();

    assert_eq!(
        (true, Vec::<MbId>::new()),
        (
            failed,
            storage
                .albums()
                .deleted_release_groups(artist)
                .await
                .expect("the artist's deleted groups"),
        ),
        "a failed album delete remembers nothing, in one transaction with the delete",
    );
}

#[tokio::test]
async fn an_artist_delete_forgets_its_deleted_release_groups() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, quality, metadata) = artist_fixtures(&storage).await;
    let pink_floyd = new_artist(ARTIST_MB, "Pink Floyd", root, quality, metadata);
    let artist = storage
        .artists()
        .create(&pink_floyd)
        .await
        .expect("artist")
        .id;
    let animals = seed_album(&storage, artist, ALBUM_MB, "Animals").await;
    storage
        .albums()
        .delete_by_operator(animals)
        .await
        .expect("delete album");

    storage
        .artists()
        .delete(artist)
        .await
        .expect("delete artist");
    let newcomer = storage
        .artists()
        .create(&pink_floyd)
        .await
        .expect("the newcomer")
        .id;

    assert_eq!(
        (artist, Vec::<MbId>::new()),
        (
            newcomer,
            storage
                .albums()
                .deleted_release_groups(newcomer)
                .await
                .expect("the newcomer's deleted groups"),
        ),
        "the artist taking the freed id inherits no deleted release group",
    );
}

async fn add_artist(storage: &Storage, fixtures: (i64, i64, i64), mb: &str, name: &str) -> i64 {
    let (root, quality, metadata) = fixtures;
    storage
        .artists()
        .create(&new_artist(mb, name, root, quality, metadata))
        .await
        .expect("create artist")
        .id
}

async fn reads_removed(storage: &Storage, artist: &str, release_group: &str) -> bool {
    storage
        .albums()
        .is_removed(&mbid(artist), &mbid(release_group))
        .await
        .expect("whether the album was removed")
}

#[tokio::test]
async fn only_the_operators_artist_delete_records_the_artist_as_removed() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let fixtures = artist_fixtures(&storage).await;
    let deleted = add_artist(&storage, fixtures, ARTIST_MB, "Camo & Krooked").await;
    seed_album(&storage, deleted, ALBUM_MB, "Cross the Line").await;
    let rolled_back = add_artist(&storage, fixtures, SECOND_ARTIST_MB, "Rolled Back").await;
    seed_album(&storage, rolled_back, SECOND_ALBUM_MB, "Added and Removed").await;

    storage
        .artists()
        .delete_by_operator(deleted)
        .await
        .expect("the operator's delete");
    storage
        .artists()
        .delete(rolled_back)
        .await
        .expect("a delete undoing an add");

    assert_eq!(
        (true, false, None),
        (
            reads_removed(&storage, ARTIST_MB, ALBUM_MB).await,
            reads_removed(&storage, SECOND_ARTIST_MB, SECOND_ALBUM_MB).await,
            storage
                .artists()
                .by_id(deleted)
                .await
                .expect("by_id")
                .map(|artist| artist.id),
        ),
        "the operator's delete removes the artist and records it as removed, so every album \
         under it reads removed; any other artist delete records nothing",
    );
}

#[tokio::test]
async fn a_removed_artist_or_release_group_reads_removed_until_it_is_stored_again() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let fixtures = artist_fixtures(&storage).await;
    let artist = add_artist(&storage, fixtures, SECOND_ARTIST_MB, "Kept").await;
    let deleted = seed_album(&storage, artist, ALBUM_MB, "Deleted Album").await;
    storage
        .albums()
        .delete_by_operator(deleted)
        .await
        .expect("the operator's album delete");
    let rolled_back = seed_album(&storage, artist, SECOND_ALBUM_MB, "Added and Removed").await;
    storage
        .albums()
        .delete(rolled_back)
        .await
        .expect("a delete undoing an adoption's add");
    let gone = add_artist(&storage, fixtures, ARTIST_MB, "Gone").await;
    storage
        .artists()
        .delete_by_operator(gone)
        .await
        .expect("the operator's delete");
    let removed = (
        reads_removed(&storage, SECOND_ARTIST_MB, ALBUM_MB).await,
        reads_removed(&storage, SECOND_ARTIST_MB, SECOND_ALBUM_MB).await,
        reads_removed(&storage, SECOND_ARTIST_MB, THIRD_ALBUM_MB).await,
        reads_removed(&storage, ARTIST_MB, THIRD_ALBUM_MB).await,
    );

    seed_album(&storage, artist, ALBUM_MB, "Deleted Album").await;
    add_artist(&storage, fixtures, ARTIST_MB, "Gone").await;

    assert_eq!(
        (
            (true, false, false, true),
            (false, false),
            vec![mbid(ALBUM_MB)],
        ),
        (
            removed,
            (
                reads_removed(&storage, SECOND_ARTIST_MB, ALBUM_MB).await,
                reads_removed(&storage, ARTIST_MB, THIRD_ALBUM_MB).await,
            ),
            storage
                .albums()
                .deleted_release_groups(artist)
                .await
                .expect("the artist's deleted groups"),
        ),
        "the release group of an album the operator deleted and any album of an artist the \
         operator deleted read removed; a group whose album the scan removed again, or one \
         never deleted, does not, and only the operator's delete leaves a group for the \
         discography re-check to skip; and each reads removed no longer once the library \
         stores it again",
    );
}

#[tokio::test]
async fn an_unmarked_unmerged_release_group_row_never_reads_removed() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let fixtures = artist_fixtures(&storage).await;
    let artist = add_artist(&storage, fixtures, SECOND_ARTIST_MB, "Kept").await;
    // Written as a delete recorded before the operator's mark existed.
    sqlx::query("INSERT INTO deleted_release_groups (artist_id, mb_id) VALUES (?1, ?2)")
        .bind(artist)
        .bind(ALBUM_MB)
        .execute(storage.pool().write())
        .await
        .expect("an unmarked, unmerged row");

    assert_eq!(
        (false, vec![mbid(ALBUM_MB)]),
        (
            reads_removed(&storage, SECOND_ARTIST_MB, ALBUM_MB).await,
            storage
                .albums()
                .deleted_release_groups(artist)
                .await
                .expect("the artist's deleted groups"),
        ),
        "a release group recorded unmarked and unmerged does not read removed, while the \
         discography re-check still skips it",
    );
}

#[tokio::test]
async fn an_operator_deleted_release_group_reads_removed_for_another_credited_artist() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let fixtures = artist_fixtures(&storage).await;
    let holder = add_artist(&storage, fixtures, SECOND_ARTIST_MB, "Voltage").await;
    add_artist(&storage, fixtures, ARTIST_MB, "Shy FX").await;
    let album = seed_album(&storage, holder, ALBUM_MB, "Amazing").await;
    storage
        .albums()
        .delete_by_operator(album)
        .await
        .expect("the operator's album delete");

    assert!(
        reads_removed(&storage, ARTIST_MB, ALBUM_MB).await,
        "a release group whose album the operator deleted reads removed for every artist a \
         candidate can name, not only the artist the album was filed under",
    );
}

#[tokio::test]
async fn the_operators_delete_of_a_kept_album_also_removes_the_groups_merged_into_it() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let fixtures = artist_fixtures(&storage).await;
    let artist = add_artist(&storage, fixtures, SECOND_ARTIST_MB, "Kept").await;
    let kept = seed_album(&storage, artist, ALBUM_MB, "Kept Album").await;
    let merged = seed_album(&storage, artist, SECOND_ALBUM_MB, "Listed Twice").await;
    storage
        .albums()
        .merge_into(AlbumMerge {
            kept,
            removed: merged,
        })
        .await
        .expect("merge");
    let after_merge = reads_removed(&storage, SECOND_ARTIST_MB, SECOND_ALBUM_MB).await;

    storage
        .albums()
        .delete_by_operator(kept)
        .await
        .expect("the operator's album delete");

    assert_eq!(
        (false, true, true),
        (
            after_merge,
            reads_removed(&storage, SECOND_ARTIST_MB, ALBUM_MB).await,
            reads_removed(&storage, SECOND_ARTIST_MB, SECOND_ALBUM_MB).await,
        ),
        "a merged group is no removal, and the operator's delete of the album kept removes \
         its own group and every group merged into it",
    );
}

// An album delete detaches the grab, and the next album added takes the freed id.
#[tokio::test]
async fn a_track_failure_is_written_only_while_the_grab_still_names_its_album() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Pink Floyd").await;
    let album = seed_album(&storage, artist, ALBUM_MB, "Animals").await;
    storage
        .tracks()
        .create(&new_track(album, None, 1, 1, "Dogs"))
        .await
        .expect("track");
    let grab = storage
        .grab_history()
        .insert(&NewGrab {
            external_id: Some("hash-animals".to_owned()),
            media_target: Some(GrabTarget {
                kind: GrabTargetKind::Album,
                id: album,
            }),
            ..test_util::new_grab("rid-animals", "Pink.Floyd.Animals.1977.FLAC", 1)
        })
        .await
        .expect("grab");
    let failure = AlbumEntry {
        release_title: "Pink.Floyd.Animals.1977.FLAC",
        grab: EntryGrab::Linked(grab.id),
        created_at: at(2),
    };
    assert_eq!(
        1,
        storage
            .track_history()
            .record_album(album, AlbumTracks::All, &failure)
            .await
            .expect("insert"),
        "the failure is written while the grab names the album",
    );

    storage.albums().delete(album).await.expect("delete album");
    let newcomer = seed_album(&storage, artist, SECOND_ALBUM_MB, "Meddle").await;
    assert_eq!(album, newcomer, "the freed id is reused");
    let newcomer_track = storage
        .tracks()
        .create(&new_track(newcomer, None, 1, 1, "Echoes"))
        .await
        .expect("track");

    assert_eq!(
        0,
        storage
            .track_history()
            .record_album(newcomer, AlbumTracks::All, &failure)
            .await
            .expect("insert"),
        "the detached grab writes nothing against the newcomer's track",
    );
    assert!(
        storage
            .track_history()
            .by_track(newcomer_track.id)
            .await
            .expect("history")
            .is_empty(),
        "the newcomer's track has no history",
    );
}

#[tokio::test]
async fn album_create_derives_cover_art_url_from_mb_id() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let created = storage
        .albums()
        .create(&new_album(artist_id, ALBUM_MB, "OK Computer"))
        .await
        .expect("create");
    assert_eq!(
        Some(cider_core::release_group_cover_art_url(&mbid(ALBUM_MB))),
        created.cover_art_url,
    );
    let loaded = storage
        .albums()
        .by_id(created.id)
        .await
        .expect("by_id")
        .expect("some");
    assert_eq!(created.cover_art_url, loaded.cover_art_url);
}

#[tokio::test]
async fn album_create_without_mb_id_leaves_cover_art_null() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let created = storage
        .albums()
        .create(&NewAlbum {
            mb_id: None,
            ..new_album(artist_id, ALBUM_MB, "Untitled")
        })
        .await
        .expect("create");
    assert_eq!(None, created.cover_art_url);
}

#[tokio::test]
async fn album_covers_for_returns_only_albums_with_a_cover() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let repo = storage.albums();
    let with_cover = repo
        .create(&new_album(artist_id, ALBUM_MB, "OK Computer"))
        .await
        .expect("with cover");
    let bare = repo
        .create(&NewAlbum {
            mb_id: None,
            ..new_album(artist_id, TRACK_MB, "Kid A")
        })
        .await
        .expect("no cover");

    let covers = repo
        .covers_for(&[with_cover.id, bare.id, 9_999])
        .await
        .expect("covers_for");
    assert_eq!(
        Some(&cider_core::release_group_cover_art_url(&mbid(ALBUM_MB))),
        covers.get(&with_cover.id),
    );
    assert!(
        !covers.contains_key(&bare.id),
        "an album with no derived cover is absent from the map",
    );
    assert!(!covers.contains_key(&9_999), "an absent album id is absent");
    assert_eq!(1, covers.len());
}

#[tokio::test]
async fn album_covers_for_empty_slice_touches_nothing() {
    let TestStorage { storage, dir: _dir } = storage().await;
    assert!(
        storage
            .albums()
            .covers_for(&[])
            .await
            .expect("covers_for")
            .is_empty()
    );
}

#[tokio::test]
async fn album_set_cover_art_url_updates_the_stored_value() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let repo = storage.albums();
    let created = repo
        .create(&NewAlbum {
            mb_id: None,
            ..new_album(artist_id, ALBUM_MB, "OK Computer")
        })
        .await
        .expect("create");
    assert_eq!(None, created.cover_art_url);

    let url = cider_core::release_group_cover_art_url(&mbid(ALBUM_MB));
    repo.set_cover_art_url(created.id, Some(&url))
        .await
        .expect("set cover");
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(Some(url), loaded.cover_art_url);
}

fn monitored_album(artist_id: i64, title: &str, monitored: bool) -> NewAlbum {
    NewAlbum {
        artist_id,
        mb_id: None,
        title: title.to_owned(),
        release_type: ReleaseType::Album,
        released_at: None,
        monitored,
    }
}

#[tokio::test]
async fn album_list_counts_for_artists_totals_and_monitored_per_artist() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, quality, metadata) = artist_fixtures(&storage).await;
    let artists = storage.artists();
    let with_albums = artists
        .create(&new_artist(
            ARTIST_MB,
            "With albums",
            root,
            quality,
            metadata,
        ))
        .await
        .expect("with albums")
        .id;
    let none_monitored = artists
        .create(&new_artist(
            ALBUM_MB,
            "None monitored",
            root,
            quality,
            metadata,
        ))
        .await
        .expect("none monitored")
        .id;
    let no_albums = artists
        .create(&new_artist(TRACK_MB, "No albums", root, quality, metadata))
        .await
        .expect("no albums")
        .id;
    let albums = storage.albums();
    for (title, monitored) in [("a", true), ("b", true), ("c", false)] {
        albums
            .create(&monitored_album(with_albums, title, monitored))
            .await
            .expect("album");
    }
    albums
        .create(&monitored_album(none_monitored, "d", false))
        .await
        .expect("album");

    let counts = albums
        .list_counts_for_artists(&[with_albums, none_monitored, no_albums, 9_999])
        .await
        .expect("list_counts_for_artists");

    assert_eq!(
        Some(&AlbumCounts {
            total: 3,
            monitored: 2,
            held: 0,
            complete: 0,
        }),
        counts.get(&with_albums)
    );
    assert_eq!(
        Some(&AlbumCounts {
            total: 1,
            monitored: 0,
            held: 0,
            complete: 0,
        }),
        counts.get(&none_monitored)
    );
    assert!(
        !counts.contains_key(&no_albums),
        "an artist with no albums has no count row"
    );
    assert!(
        !counts.contains_key(&9_999),
        "an unknown artist has no count row"
    );
    assert_eq!(2, counts.len());
}

#[tokio::test]
async fn album_list_counts_for_artists_empty_input_returns_empty_map() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let counts = storage
        .albums()
        .list_counts_for_artists(&[])
        .await
        .expect("list_counts_for_artists");
    assert!(counts.is_empty());
}

#[tokio::test]
async fn album_counts_for_artists_count_the_held_and_the_complete_albums() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Held").await;
    for (mb, title, monitored, tracks, filed) in [
        (ALBUM_MB, "Complete", false, 2, 2),
        (ALBUM_MB_2, "Partial", true, 2, 1),
        (ALBUM_MB_3, "Empty", true, 2, 0),
    ] {
        seed_album_shaped(
            &storage,
            artist,
            mb,
            title,
            Some(at(1_000)),
            monitored,
            tracks,
            filed,
        )
        .await;
    }

    assert_eq!(
        HashMap::from([(
            artist,
            AlbumCounts {
                total: 3,
                monitored: 2,
                held: 2,
                complete: 1,
            },
        )]),
        storage
            .albums()
            .list_counts_for_artists(&[artist])
            .await
            .expect("counts"),
        "an album with a file is held whether it is monitored or not, and complete with every one",
    );
}

#[tokio::test]
async fn shelf_totals_count_the_artists_and_albums_with_a_file() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, quality, metadata) = artist_fixtures(&storage).await;
    let create = async |mb, name| {
        storage
            .artists()
            .create(&new_artist(mb, name, root, quality, metadata))
            .await
            .expect("artist")
            .id
    };
    let holding = create(ARTIST_MB, "Holding").await;
    let listed = create(TRACK_MB, "Listed").await;
    for (artist, mb, title, filed) in [
        (holding, ALBUM_MB, "Whole", 2),
        (holding, ALBUM_MB_2, "Part", 1),
        (listed, ALBUM_MB_3, "Nothing", 0),
    ] {
        seed_album_shaped(&storage, artist, mb, title, Some(at(1_000)), true, 2, filed).await;
    }

    assert_eq!(
        ShelfTotals {
            artists: 1,
            albums: 2,
        },
        storage.albums().shelf_totals().await.expect("totals"),
    );
}

struct StudioCase {
    title: &'static str,
    release_type: ReleaseType,
    tracks: u16,
    filed: u16,
    // The numbers of the tracks off the standard edition.
    optional: &'static [usize],
    monitored: bool,
}

impl StudioCase {
    const fn album(title: &'static str, tracks: u16, filed: u16) -> Self {
        Self {
            title,
            release_type: ReleaseType::Album,
            tracks,
            filed,
            optional: &[],
            monitored: false,
        }
    }

    async fn store(&self, storage: &Storage, artist: i64, mb: &str) {
        let (album, tracks) = album_with_tracks(storage, artist, mb, self.tracks).await;
        storage
            .albums()
            .update(
                album,
                &AlbumUpdate {
                    title: Some(self.title.to_owned()),
                    release_type: Some(self.release_type),
                    monitored: Some(self.monitored),
                },
            )
            .await
            .expect("shape the album");
        let marks: Vec<i64> = self
            .optional
            .iter()
            .map(|number| tracks[number - 1])
            .collect();
        storage
            .tracks()
            .mark_edition_extras(album, &marks, at(5))
            .await
            .expect("mark the optional tracks");
        for track in tracks.iter().take(usize::from(self.filed)) {
            storage
                .track_files()
                .insert(&new_track_file(*track, &format!("/music/{track}.flac")))
                .await
                .expect("a file");
        }
    }
}

#[tokio::test]
async fn studio_albums_lacking_counts_what_monitoring_them_changes() {
    const LEFT_OUT: &str = "Left out of the artist page";
    let TestStorage { storage, dir: _dir } = storage().await;
    let fixtures = artist_fixtures(&storage).await;
    let artist = add_artist(&storage, fixtures, ARTIST_MB, "Brian Eno").await;
    let other = add_artist(&storage, fixtures, TRACK_MB, "Another").await;
    let cases = [
        StudioCase::album("No track list", 0, 0),
        StudioCase::album("Nothing held", 2, 0),
        StudioCase::album("Partly held", 2, 1),
        StudioCase::album("Complete", 2, 2),
        StudioCase {
            optional: &[2],
            ..StudioCase::album("Lacking a bonus track alone", 2, 1)
        },
        StudioCase {
            optional: &[1, 2, 3],
            ..StudioCase::album("Every track optional", 3, 1)
        },
        StudioCase::album(LEFT_OUT, 2, 0),
        StudioCase {
            monitored: true,
            ..StudioCase::album("Monitored", 2, 0)
        },
        StudioCase {
            release_type: ReleaseType::Ep,
            ..StudioCase::album("An EP", 2, 0)
        },
        StudioCase {
            release_type: ReleaseType::Live,
            ..StudioCase::album("A live record", 2, 0)
        },
    ];
    let mut listed = Vec::new();
    for (index, case) in cases.iter().enumerate() {
        let mb = format!("a1b2c3d4-0000-4000-8000-{index:012}");
        case.store(&storage, artist, &mb).await;
        if case.title != LEFT_OUT {
            listed.push(mbid(&mb));
        }
    }
    storage
        .albums()
        .note_discography(artist, &listed)
        .await
        .expect("note the discography");
    let (others, _) = album_with_tracks(&storage, other, ALBUM_MB_2, 1).await;
    storage
        .albums()
        .set_monitored(others, false)
        .await
        .expect("the other artist's album, not monitored");

    let lacking = storage.albums().studio_albums_lacking(artist).await;
    let monitored = storage.albums().monitor_studio_albums(artist, 3).await;
    let left = storage.albums().studio_albums_lacking(artist).await;

    assert_eq!(
        (
            3,
            StudioMonitoring::Monitored,
            0,
            BTreeSet::from(
                ["Monitored", "No track list", "Nothing held", "Partly held"].map(str::to_owned)
            ),
        ),
        (
            lacking.expect("the count"),
            monitored.expect("the albums monitored"),
            left.expect("the count again"),
            monitored_titles(&storage).await,
        ),
        "the write monitors exactly the counted albums: never one held in full but for optional \
         tracks, an EP, a live record, one the artist page leaves out or another artist's",
    );
}

async fn monitored_titles(storage: &Storage) -> BTreeSet<String> {
    storage
        .albums()
        .monitored()
        .await
        .expect("monitored albums")
        .into_iter()
        .map(|album| album.title)
        .collect()
}

async fn artist_lacking_three_studio_albums(storage: &Storage) -> i64 {
    let artist = seed_artist(storage, ARTIST_MB, "Brian Eno").await;
    for (index, title) in ["Another Green World", "Discreet Music", "Nerve Net"]
        .into_iter()
        .enumerate()
    {
        StudioCase::album(title, 2, 0)
            .store(
                storage,
                artist,
                &format!("a1b2c3d4-0000-4000-8000-{index:012}"),
            )
            .await;
    }
    artist
}

#[tokio::test]
async fn an_album_stored_as_left_out_is_no_studio_album_until_the_discography_lists_it() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Brian Eno").await;
    let albums = storage.albums();
    albums
        .create_left_out(&NewAlbum {
            mb_id: Some(mbid(ALBUM_MB)),
            ..monitored_album(artist, "Live in Praha", false)
        })
        .await
        .expect("the album");

    let stored = albums.studio_albums_lacking(artist).await;
    albums
        .note_discography(artist, &[mbid(ALBUM_MB)])
        .await
        .expect("a re-check finding the album listed");
    let listed = albums.studio_albums_lacking(artist).await;

    assert_eq!(
        (0, 1),
        (
            stored.expect("the count"),
            listed.expect("the count once listed")
        ),
        "the mark holds from the insert until a re-check lists the album",
    );
}

#[tokio::test]
async fn studio_albums_are_monitored_only_under_the_number_the_artist_lacks() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = artist_lacking_three_studio_albums(&storage).await;

    for named in [0, 2, 4, u64::MAX] {
        assert_eq!(
            (
                StudioMonitoring::CountChanged { lacking: 3 },
                BTreeSet::new()
            ),
            (
                storage
                    .albums()
                    .monitor_studio_albums(artist, named)
                    .await
                    .expect("a wrong number is no error"),
                monitored_titles(&storage).await,
            ),
            "asked for {named} of 3, nothing is monitored and the answer says how many there are",
        );
    }
}

#[tokio::test]
async fn of_two_requests_for_the_same_studio_albums_only_one_monitors_them() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = artist_lacking_three_studio_albums(&storage).await;
    let albums = storage.albums();

    let (first, second) = tokio::join!(
        albums.monitor_studio_albums(artist, 3),
        albums.monitor_studio_albums(artist, 3),
    );

    let mut answers = [
        first.expect("the first write"),
        second.expect("the second write"),
    ];
    answers.sort_by_key(|answer| *answer != StudioMonitoring::Monitored);
    assert_eq!(
        [
            StudioMonitoring::Monitored,
            StudioMonitoring::CountChanged { lacking: 0 },
        ],
        answers,
        "the second finds none of its three left",
    );
}

#[tokio::test]
async fn the_monitored_albums_are_listed_by_title() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Monitored").await;
    for (title, monitored) in [("Meddle", true), ("Obscured", false), ("Animals", true)] {
        storage
            .albums()
            .create(&monitored_album(artist, title, monitored))
            .await
            .expect("album");
    }

    let titles: Vec<String> = storage
        .albums()
        .monitored()
        .await
        .expect("monitored albums")
        .into_iter()
        .map(|album| album.title)
        .collect();

    assert_eq!(vec!["Animals".to_owned(), "Meddle".to_owned()], titles);
}

#[tokio::test]
async fn cover_fallbacks_returns_the_newest_covered_album_per_artist() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, quality, metadata) = artist_fixtures(&storage).await;
    let artists = storage.artists();
    let with_covers = artists
        .create(&new_artist(ARTIST_MB, "Covered", root, quality, metadata))
        .await
        .expect("covered")
        .id;
    let without = artists
        .create(&new_artist(ALBUM_MB, "Bare", root, quality, metadata))
        .await
        .expect("bare")
        .id;

    // Two dated albums; the newer one's cover must win.
    let older_mb = "b2b2b2b2-1111-2222-3333-555555555555";
    let newer_mb = "c3c3c3c3-1111-2222-3333-666666666666";
    let mut older = new_album(with_covers, older_mb, "Older");
    older.released_at = Some(at(1_000));
    let mut newer = new_album(with_covers, newer_mb, "Newer");
    newer.released_at = Some(at(9_000));
    storage.albums().create(&older).await.expect("older");
    storage.albums().create(&newer).await.expect("newer");

    let covers = storage
        .albums()
        .cover_fallbacks_for_artists(&[with_covers, without, 9_999])
        .await
        .expect("cover_fallbacks_for_artists");

    assert_eq!(
        Some(&cider_core::release_group_cover_art_url(&mbid(newer_mb))),
        covers.get(&with_covers),
        "the newest album's cover is the fallback",
    );
    assert!(
        !covers.contains_key(&without),
        "an artist with no album has no fallback"
    );
    assert!(
        !covers.contains_key(&9_999),
        "an unknown artist has no fallback"
    );
}

#[tokio::test]
async fn cover_fallbacks_empty_input_returns_empty_map() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let covers = storage
        .albums()
        .cover_fallbacks_for_artists(&[])
        .await
        .expect("cover_fallbacks_for_artists");
    assert!(covers.is_empty());
}

#[tokio::test]
async fn album_artists_for_maps_each_album_to_its_owning_artist() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, quality, metadata) = artist_fixtures(&storage).await;
    let artists = storage.artists();
    let artist_a = artists
        .create(&new_artist(ARTIST_MB, "Artist A", root, quality, metadata))
        .await
        .expect("artist a")
        .id;
    let artist_b = artists
        .create(&new_artist(ALBUM_MB, "Artist B", root, quality, metadata))
        .await
        .expect("artist b")
        .id;
    let albums = storage.albums();
    let album_a = albums
        .create(&new_album(artist_a, ALBUM_MB_2, "Album A"))
        .await
        .expect("album a")
        .id;
    let album_b = albums
        .create(&new_album(artist_b, ALBUM_MB_3, "Album B"))
        .await
        .expect("album b")
        .id;

    let owners = storage
        .albums()
        .artists_for(&[album_a, album_b, 9_999])
        .await
        .expect("artists_for");

    assert_eq!(Some(&artist_a), owners.get(&album_a));
    assert_eq!(Some(&artist_b), owners.get(&album_b));
    assert!(
        !owners.contains_key(&9_999),
        "an album id with no row has no owner entry"
    );
    assert_eq!(2, owners.len());
}

#[tokio::test]
async fn album_artists_for_empty_input_returns_empty_map() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let owners = storage
        .albums()
        .artists_for(&[])
        .await
        .expect("artists_for");
    assert!(owners.is_empty());
}

const ALBUM_MB_2: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
const ALBUM_MB_3: &str = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";

#[tokio::test]
async fn album_list_track_facets_totals_have_per_album() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Facets").await;
    let full = seed_album(&storage, artist, ALBUM_MB, "Full").await;
    let partial = seed_album(&storage, artist, TRACK_MB, "Partial").await;
    let zero_files = seed_album(&storage, artist, ALBUM_MB_2, "ZeroFiles").await;
    let track_less = seed_album(&storage, artist, ALBUM_MB_3, "TrackLess").await;

    let tracks = storage.tracks();
    let files = storage.track_files();

    // Full: two tracks, both backed by a file. One track carries a second file,
    // which must NOT inflate the counts (have counts tracks, not files).
    let f1 = tracks
        .create(&new_track(full, None, 1, 1, "f1"))
        .await
        .expect("track")
        .id;
    let f2 = tracks
        .create(&new_track(full, None, 1, 2, "f2"))
        .await
        .expect("track")
        .id;
    files
        .insert(&new_track_file(f1, "/data/music/full-1.flac"))
        .await
        .expect("file");
    files
        .insert(&new_track_file(f1, "/data/music/full-1-upgrade.flac"))
        .await
        .expect("file");
    files
        .insert(&new_track_file(f2, "/data/music/full-2.flac"))
        .await
        .expect("file");

    // Partial: two tracks, only one backed by a file.
    let p1 = tracks
        .create(&new_track(partial, None, 1, 1, "p1"))
        .await
        .expect("track")
        .id;
    tracks
        .create(&new_track(partial, None, 1, 2, "p2"))
        .await
        .expect("track");
    files
        .insert(&new_track_file(p1, "/data/music/partial-1.flac"))
        .await
        .expect("file");

    // Zero files: one track, no file.
    tracks
        .create(&new_track(zero_files, None, 1, 1, "z1"))
        .await
        .expect("track");

    let facets = storage
        .albums()
        .list_track_facets_for_albums(&[full, partial, zero_files, track_less, 9_999])
        .await
        .expect("list_track_facets_for_albums");

    assert_eq!(
        Some(&AlbumTrackFacets {
            total: 2,
            have: 2,
            missing: 0,
        }),
        facets.get(&full),
        "both tracks have a file; a track's second file does not inflate have/total",
    );
    assert_eq!(
        Some(&AlbumTrackFacets {
            total: 2,
            have: 1,
            missing: 1,
        }),
        facets.get(&partial),
    );
    assert_eq!(
        Some(&AlbumTrackFacets {
            total: 1,
            have: 0,
            missing: 1,
        }),
        facets.get(&zero_files),
    );
    assert!(
        !facets.contains_key(&track_less),
        "an album with no tracks has no facet row",
    );
    assert!(
        !facets.contains_key(&9_999),
        "an unknown album has no facet row",
    );
    assert_eq!(3, facets.len());
}

#[tokio::test]
async fn album_list_track_facets_empty_input_returns_empty_map() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let facets = storage
        .albums()
        .list_track_facets_for_albums(&[])
        .await
        .expect("list_track_facets_for_albums");
    assert!(facets.is_empty());
}

#[tokio::test]
async fn album_edition_judged_at_answers_for_the_albums_the_track_refresh_compared() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Edition").await;
    let judged = seed_album(&storage, artist, ALBUM_MB, "Judged").await;
    let unjudged = seed_album(&storage, artist, ALBUM_MB_2, "Unjudged").await;
    storage
        .tracks()
        .mark_edition_extras(judged, &[], at(700))
        .await
        .expect("compare the album with its standard edition");

    let stamps = (
        storage
            .albums()
            .edition_judged_at(&[judged, unjudged, 9_999])
            .await
            .expect("edition stamps"),
        storage
            .albums()
            .edition_judged_at(&[])
            .await
            .expect("no ids"),
    );

    assert_eq!(
        (HashMap::from([(judged, at(700))]), HashMap::new()),
        stamps,
        "only a compared album has a stamp; an unjudged or unknown album has no entry",
    );
}

fn edition_track(disc_number: u16, track_number: u16, optional: bool) -> EditionTrack {
    EditionTrack {
        mb_id: None,
        disc_number,
        track_number,
        title: format!("Track {disc_number}-{track_number}"),
        duration_ms: None,
        optional,
    }
}

#[tokio::test]
async fn populate_edition_fills_a_track_less_album_and_records_its_release() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Edition").await;
    let deluxe = seed_album(&storage, artist, ALBUM_MB, "Deluxe").await;
    let standard = seed_album(&storage, artist, ALBUM_MB_2, "Standard").await;
    let release = mbid("24036e7c-ef22-40db-a688-d30f2b9f4b44");

    let populated = (
        storage
            .tracks()
            .populate_edition(
                deluxe,
                &AlbumEdition::Release(release.clone()),
                &[edition_track(1, 1, false), edition_track(2, 1, true)],
                at(800),
            )
            .await
            .expect("populate the deluxe album"),
        storage
            .tracks()
            .populate_edition(
                standard,
                &AlbumEdition::Standard,
                &[edition_track(1, 1, false)],
                at(800),
            )
            .await
            .expect("populate the standard album"),
    );
    let tracks = storage.tracks().by_album(deluxe).await.expect("tracks");
    let marks = storage
        .tracks()
        .edition_extras(deluxe)
        .await
        .expect("marks");

    assert_eq!(
        (
            (true, true),
            vec![(1, 1, None), (2, 1, Some(EditionExtra::Optional))],
            (
                Some(AlbumEdition::Release(release)),
                Some(AlbumEdition::Standard),
                None,
            ),
            HashMap::from([(deluxe, at(800)), (standard, at(800))]),
            Vec::<Album>::new(),
        ),
        (
            populated,
            tracks
                .iter()
                .map(|track| {
                    (
                        track.disc_number,
                        track.track_number,
                        marks.get(&track.id).copied(),
                    )
                })
                .collect::<Vec<_>>(),
            (
                storage.albums().edition(deluxe).await.expect("edition"),
                storage.albums().edition(standard).await.expect("edition"),
                storage.albums().edition(9_999).await.expect("edition"),
            ),
            storage
                .albums()
                .edition_judged_at(&[deluxe, standard])
                .await
                .expect("edition stamps"),
            storage
                .albums()
                .track_refresh_candidates(artist)
                .await
                .expect("refresh candidates"),
        ),
        "the deluxe album holds both tracks, its bonus disc optional, and records its \
         release; the standard one records none; both are stamped refreshed and judged",
    );
}

#[tokio::test]
async fn populate_edition_writes_nothing_on_an_album_that_holds_a_track() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Edition").await;
    let album = seed_album(&storage, artist, ALBUM_MB, "Held").await;
    storage
        .tracks()
        .create(&new_track(album, None, 1, 1, "Track 1-1"))
        .await
        .expect("the album holds a track");

    let populated = storage
        .tracks()
        .populate_edition(
            album,
            &AlbumEdition::Release(mbid("24036e7c-ef22-40db-a688-d30f2b9f4b44")),
            &[edition_track(1, 2, true)],
            at(800),
        )
        .await
        .expect("the populate runs");

    assert_eq!(
        (false, 1, Some(AlbumEdition::Standard), HashMap::new()),
        (
            populated,
            storage
                .tracks()
                .by_album(album)
                .await
                .expect("tracks")
                .len(),
            storage.albums().edition(album).await.expect("edition"),
            storage
                .albums()
                .edition_judged_at(&[album])
                .await
                .expect("edition stamps"),
        ),
        "an album that already holds a track keeps it alone, on its standard edition, unstamped",
    );
}

fn new_track_file_at(
    track_id: i64,
    path: &str,
    quality: Option<QualityTier>,
    size_bytes: u64,
    imported_secs: i64,
) -> NewTrackFile {
    NewTrackFile {
        track_id,
        path: path.to_owned(),
        size_bytes,
        quality,
        parsed: None,
        imported_at: at(imported_secs),
        grab_id: None,
    }
}

#[tokio::test]
async fn album_list_file_aggregates_rolls_count_size_latest_and_dominant() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Aggregates").await;
    let album = seed_album(&storage, artist, ALBUM_MB, "Mixed").await;
    let empty = seed_album(&storage, artist, ALBUM_MB_2, "Empty").await;

    let tracks = storage.tracks();
    let files = storage.track_files();
    let t1 = tracks
        .create(&new_track(album, None, 1, 1, "t1"))
        .await
        .expect("track")
        .id;
    let t2 = tracks
        .create(&new_track(album, None, 1, 2, "t2"))
        .await
        .expect("track")
        .id;
    let t3 = tracks
        .create(&new_track(album, None, 1, 3, "t3"))
        .await
        .expect("track")
        .id;
    // Two Flac files, one Mp3_320, and one unclassified (NULL quality). Flac is
    // the dominant tier (2 files); the NULL file counts toward size/count but
    // casts no dominance vote.
    files
        .insert(&new_track_file_at(
            t1,
            "/m/1.flac",
            Some(QualityTier::Flac),
            100,
            3_000,
        ))
        .await
        .expect("f1");
    files
        .insert(&new_track_file_at(
            t1,
            "/m/1b.flac",
            Some(QualityTier::Flac),
            200,
            3_100,
        ))
        .await
        .expect("f2");
    files
        .insert(&new_track_file_at(
            t2,
            "/m/2.mp3",
            Some(QualityTier::Mp3_320),
            50,
            3_050,
        ))
        .await
        .expect("f3");
    files
        .insert(&new_track_file_at(t3, "/m/3.bin", None, 25, 3_200))
        .await
        .expect("f4");

    let aggregates = storage
        .albums()
        .list_file_aggregates_for_albums(&[album, empty, 9_999])
        .await
        .expect("list_file_aggregates_for_albums");

    let agg = aggregates.get(&album).expect("album has an aggregate");
    assert_eq!(4, agg.track_file_count, "every file counts");
    assert_eq!(375, agg.total_size_bytes, "100 + 200 + 50 + 25");
    assert_eq!(Some(at(3_200)), agg.latest_imported_at, "the newest import");
    assert_eq!(
        Some(QualityTier::Flac),
        agg.dominant_quality,
        "Flac carries two files; the others one each",
    );
    assert!(
        !aggregates.contains_key(&empty),
        "an album with no files has no aggregate row",
    );
    assert!(
        !aggregates.contains_key(&9_999),
        "an unknown album has no aggregate row",
    );
    assert_eq!(1, aggregates.len());
}

#[tokio::test]
async fn album_list_file_aggregates_breaks_a_dominance_tie_by_higher_ord() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Tie").await;
    let album = seed_album(&storage, artist, ALBUM_MB, "Tied").await;
    let tracks = storage.tracks();
    let files = storage.track_files();
    let t1 = tracks
        .create(&new_track(album, None, 1, 1, "t1"))
        .await
        .expect("track")
        .id;
    let t2 = tracks
        .create(&new_track(album, None, 1, 2, "t2"))
        .await
        .expect("track")
        .id;
    // One Flac, one Mp3_320 — a 1-1 frequency tie. The rule breaks it toward the
    // higher-ranked tier by `QualityTier`'s derived `Ord`; the audio tiers are
    // declared `Flac` before `Mp3_320`, so `Mp3_320` outranks `Flac` and wins.
    files
        .insert(&new_track_file_at(
            t1,
            "/t/1.flac",
            Some(QualityTier::Flac),
            10,
            3_000,
        ))
        .await
        .expect("f1");
    files
        .insert(&new_track_file_at(
            t2,
            "/t/2.mp3",
            Some(QualityTier::Mp3_320),
            10,
            3_000,
        ))
        .await
        .expect("f2");
    let aggregates = storage
        .albums()
        .list_file_aggregates_for_albums(&[album])
        .await
        .expect("list_file_aggregates_for_albums");
    assert_eq!(
        Some(QualityTier::Mp3_320),
        aggregates.get(&album).expect("aggregate").dominant_quality,
        "a frequency tie resolves to the higher-Ord tier deterministically",
    );
}

#[tokio::test]
async fn album_list_file_aggregates_all_unclassified_reports_no_dominant() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Unclassified").await;
    let album = seed_album(&storage, artist, ALBUM_MB, "Raw").await;
    let track = storage
        .tracks()
        .create(&new_track(album, None, 1, 1, "t1"))
        .await
        .expect("track")
        .id;
    storage
        .track_files()
        .insert(&new_track_file_at(track, "/u/1.bin", None, 5, 3_000))
        .await
        .expect("file");
    let aggregates = storage
        .albums()
        .list_file_aggregates_for_albums(&[album])
        .await
        .expect("list_file_aggregates_for_albums");
    let agg = aggregates.get(&album).expect("aggregate");
    assert_eq!(1, agg.track_file_count);
    assert_eq!(None, agg.dominant_quality, "no file is classified");
}

#[tokio::test]
async fn album_list_file_aggregates_empty_input_returns_empty_map() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let aggregates = storage
        .albums()
        .list_file_aggregates_for_albums(&[])
        .await
        .expect("list_file_aggregates_for_albums");
    assert!(aggregates.is_empty());
}

#[tokio::test]
async fn album_list_all_with_artist_joins_the_name_and_orders_by_title() {
    let TestStorage { storage, dir: _dir } = storage().await;
    // Two artists share one root / quality / metadata fixture (a second
    // `artist_fixtures` call would re-create the fixed-path root folder).
    let (root, quality, metadata) = artist_fixtures(&storage).await;
    let repo = storage.artists();
    let floyd = repo
        .create(&new_artist(
            ARTIST_MB,
            "Pink Floyd",
            root,
            quality,
            metadata,
        ))
        .await
        .expect("floyd")
        .id;
    let radiohead = repo
        .create(&new_artist(ALBUM_MB, "Radiohead", root, quality, metadata))
        .await
        .expect("radiohead")
        .id;
    seed_album(&storage, floyd, TRACK_MB, "The Wall").await;
    seed_album(&storage, floyd, ALBUM_MB_2, "Animals").await;
    seed_album(&storage, radiohead, ALBUM_MB_3, "OK Computer").await;

    let listed = storage
        .albums()
        .list_all_with_artist()
        .await
        .expect("list_all_with_artist");

    let titles: Vec<&str> = listed
        .iter()
        .map(|entry| entry.album.title.as_str())
        .collect();
    assert_eq!(
        vec!["Animals", "OK Computer", "The Wall"],
        titles,
        "every album across the library, ordered by title",
    );
    let ok_computer = listed
        .iter()
        .find(|entry| entry.album.title == "OK Computer")
        .expect("OK Computer present");
    assert_eq!("Radiohead", ok_computer.artist_name);
    assert_eq!(radiohead, ok_computer.album.artist_id);
    let animals = listed
        .iter()
        .find(|entry| entry.album.title == "Animals")
        .expect("Animals present");
    assert_eq!("Pink Floyd", animals.artist_name);
}

#[tokio::test]
async fn album_list_all_with_artist_empty_library_is_empty() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let listed = storage
        .albums()
        .list_all_with_artist()
        .await
        .expect("list_all_with_artist");
    assert!(listed.is_empty());
}

#[tokio::test]
async fn an_album_title_that_is_not_utf8_fails_the_list_not_the_task() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let album = seed_album(&storage, artist, ALBUM_MB, "OK Computer").await;
    sqlx::query("UPDATE albums SET title = CAST(X'FF' AS TEXT) WHERE id = ?1")
        .bind(album)
        .execute(storage.pool().write())
        .await
        .expect("store a title that is not UTF-8");

    let read = storage.albums().list_all_with_artist().await;

    assert!(
        matches!(
            read,
            Err(StorageError::Query {
                source: sqlx::Error::ColumnDecode { .. }
            })
        ),
        "a stored album title that is not UTF-8 fails the list with a decode error, got {read:?}",
    );
}

#[tokio::test]
async fn album_releases_between_lists_the_window_with_the_artist() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Axel Boman").await;
    let albums = storage.albums();
    for (mb, title, released, monitored) in [
        (ALBUM_MB, "Before", 99, true),
        (ALBUM_MB_2, "Low Season", 150, true),
        (ALBUM_MB_3, "Quiet", 100, false),
        (TRACK_MB, "Window end", 200, true),
    ] {
        albums
            .create(&NewAlbum {
                released_at: Some(at(released)),
                monitored,
                ..new_album(artist, mb, title)
            })
            .await
            .expect("album");
    }

    let releases = albums
        .releases_between(at(100), at(200))
        .await
        .expect("releases");

    assert_eq!(
        vec![
            ("Quiet".to_owned(), "Axel Boman".to_owned()),
            ("Low Season".to_owned(), "Axel Boman".to_owned()),
        ],
        releases
            .into_iter()
            .map(|release| (release.album.title, release.artist_name))
            .collect::<Vec<_>>(),
    );
}

#[tokio::test]
async fn album_track_refresh_candidates_are_the_unstamped_linked_albums_worth_filling() {
    const ALBUM_MB_4: &str = "cccccccc-cccc-4ccc-8ccc-cccccccccccc";
    const OTHER_ARTIST_MB: &str = "a74b1b7f-71a5-4011-9441-d0b5e4122711";

    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, quality, metadata) = artist_fixtures(&storage).await;
    let artists = storage.artists();
    let artist_id = artists
        .create(&new_artist(ARTIST_MB, "Radiohead", root, quality, metadata))
        .await
        .expect("artist")
        .id;
    let other_artist = artists
        .create(&new_artist(
            OTHER_ARTIST_MB,
            "Portishead",
            root,
            quality,
            metadata,
        ))
        .await
        .expect("other artist")
        .id;
    let albums = storage.albums();
    let create = async |album: NewAlbum| albums.create(&album).await.expect("album").id;
    let monitored_trackless = create(new_album(artist_id, ALBUM_MB, "A Monitored")).await;
    let unmonitored_with_track = create(NewAlbum {
        monitored: false,
        ..new_album(artist_id, ALBUM_MB_2, "B Unmonitored With A Track")
    })
    .await;
    create(NewAlbum {
        monitored: false,
        ..new_album(artist_id, ALBUM_MB_3, "C Unmonitored Track-less")
    })
    .await;
    let stamped = create(new_album(artist_id, ALBUM_MB_4, "D Stamped")).await;
    create(NewAlbum {
        mb_id: None,
        ..new_album(artist_id, ALBUM_MB, "E Unlinked")
    })
    .await;
    create(new_album(
        other_artist,
        "dddddddd-dddd-4ddd-8ddd-dddddddddddd",
        "F Other Artist",
    ))
    .await;
    storage
        .tracks()
        .create(&new_track(unmonitored_with_track, None, 1, 1, "Track"))
        .await
        .expect("track");
    albums
        .mark_tracks_refreshed(stamped, at(5_000))
        .await
        .expect("stamp");

    assert_eq!(
        vec![monitored_trackless, unmonitored_with_track],
        refresh_candidate_ids(&storage, artist_id).await,
        "an unstamped, release-group-linked album of the artist is a candidate when \
         it is monitored or already holds a track",
    );
}

#[tokio::test]
async fn a_stamped_track_less_album_is_a_refresh_candidate_again_once_its_artist_was_checked() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let trackless = seed_album(&storage, artist_id, ALBUM_MB, "A Track-less").await;
    let with_track = seed_album(&storage, artist_id, ALBUM_MB_2, "B With A Track").await;
    storage
        .tracks()
        .create(&new_track(with_track, None, 1, 1, "Track"))
        .await
        .expect("track");
    let unmonitored = storage
        .albums()
        .create(&NewAlbum {
            monitored: false,
            ..new_album(artist_id, ALBUM_MB_3, "C Unmonitored Track-less")
        })
        .await
        .expect("album")
        .id;
    for album in [trackless, with_track, unmonitored] {
        storage
            .albums()
            .mark_tracks_refreshed(album, at(5_000))
            .await
            .expect("stamp");
    }
    let candidates_checked_at = async |checked: i64| {
        storage
            .artists()
            .mark_discography_checked(artist_id, at(checked))
            .await
            .expect("discography check");
        refresh_candidate_ids(&storage, artist_id).await
    };

    let never_checked = refresh_candidate_ids(&storage, artist_id).await;
    let checked_with_the_stamp = candidates_checked_at(5_000).await;
    let checked_after_the_stamp = candidates_checked_at(5_001).await;

    assert_eq!(
        (Vec::new(), Vec::new(), vec![trackless]),
        (
            never_checked,
            checked_with_the_stamp,
            checked_after_the_stamp
        ),
        "only the monitored track-less album comes back, and only after a check later than \
         its stamp",
    );
}

#[tokio::test]
async fn album_mark_tracks_refreshed_on_a_missing_album_is_a_no_op() {
    let TestStorage { storage, dir: _dir } = storage().await;
    assert!(
        storage
            .albums()
            .mark_tracks_refreshed(9_999, at(5_000))
            .await
            .is_ok(),
        "stamping an album that does not exist writes nothing and is not an error",
    );
}

async fn seed_album_for_tracks(storage: &Storage) -> i64 {
    let artist_id = seed_artist(storage, ARTIST_MB, "Radiohead").await;
    seed_album(storage, artist_id, ALBUM_MB, "OK Computer").await
}

#[tokio::test]
async fn track_create_round_trips_by_id() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_album_for_tracks(&storage).await;
    let repo = storage.tracks();
    let created = repo
        .create(&new_track(album_id, Some(TRACK_MB), 1, 5, "Karma Police"))
        .await
        .expect("create");
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(created, loaded);
    assert_eq!("Karma Police", loaded.title);
    assert_eq!(Some(261_000), loaded.duration_ms);
}

#[tokio::test]
async fn track_duplicate_disc_track_within_album_is_rejected() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_album_for_tracks(&storage).await;
    let repo = storage.tracks();
    repo.create(&new_track(album_id, None, 1, 5, "Karma Police"))
        .await
        .expect("first");
    let err = repo
        .create(&new_track(album_id, None, 1, 5, "Different"))
        .await;
    assert!(
        err.is_err(),
        "UNIQUE (album_id, disc_number, track_number) must reject a duplicate",
    );
}

#[tokio::test]
async fn track_create_accepts_a_recording_already_on_another_album() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let first_album = seed_album(&storage, artist_id, ALBUM_MB, "OK Computer").await;
    let second_album = seed_album(&storage, artist_id, ALBUM_MB_2, "Airbag EP").await;
    let repo = storage.tracks();
    repo.create(&new_track(
        first_album,
        Some(TRACK_MB),
        1,
        5,
        "Karma Police",
    ))
    .await
    .expect("the recording's first album");

    let second = repo
        .create(&new_track(
            second_album,
            Some(TRACK_MB),
            1,
            1,
            "Karma Police",
        ))
        .await
        .map(|track| Track { id: 0, ..track });

    assert_eq!(
        Ok(Track {
            id: 0,
            album_id: second_album,
            mb_id: Some(mbid(TRACK_MB)),
            disc_number: 1,
            track_number: 1,
            title: "Karma Police".to_owned(),
            duration_ms: Some(261_000),
        }),
        second.map_err(|err| err.to_string()),
        "a recording already on one album must be storable on another album — track \
         identity is the album slot, not the recording (surrogate id masked)",
    );
}

#[tokio::test]
async fn track_by_album_lists_the_albums_tracks() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_album_for_tracks(&storage).await;
    let repo = storage.tracks();
    repo.create(&new_track(album_id, None, 1, 1, "Airbag"))
        .await
        .expect("t1");
    repo.create(&new_track(album_id, None, 1, 2, "Paranoid Android"))
        .await
        .expect("t2");
    let listed = repo.by_album(album_id).await.expect("by_album");
    assert_eq!(2, listed.len());
}

#[tokio::test]
async fn track_by_recording_lists_each_albums_track_of_the_recording() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let album = seed_album(&storage, artist_id, ALBUM_MB, "OK Computer").await;
    let compilation = seed_album(
        &storage,
        artist_id,
        "1e477f68-c407-4eae-ad01-518528cedc2c",
        "The Best Of",
    )
    .await;
    let repo = storage.tracks();
    let mut ids = Vec::new();
    for (album_id, recording, number) in [
        (album, Some(TRACK_MB), 6),
        (album, None, 7),
        (compilation, Some(RECORDING_2), 1),
        (compilation, Some(TRACK_MB), 4),
    ] {
        ids.push(
            repo.create(&new_track(album_id, recording, 1, number, "Karma Police"))
                .await
                .expect("create")
                .id,
        );
    }

    let listed: Vec<(i64, i64)> = repo
        .by_recording(&mbid(TRACK_MB))
        .await
        .expect("by_recording")
        .into_iter()
        .map(|track| (track.album_id, track.id))
        .collect();

    assert_eq!(
        vec![(album, ids[0]), (compilation, ids[3])],
        listed,
        "the album's and the compilation's tracks of the recording, never another recording's \
         or one with none",
    );
}

#[tokio::test]
async fn track_create_with_unknown_album_violates_fk() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let err = storage
        .tracks()
        .create(&new_track(9_999, None, 1, 1, "Orphan"))
        .await;
    assert!(err.is_err(), "unknown album_id must violate the FK");
}

#[tokio::test]
async fn track_update_patches_title_and_duration() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_album_for_tracks(&storage).await;
    let repo = storage.tracks();
    let created = repo
        .create(&new_track(album_id, None, 1, 5, "Karma Police"))
        .await
        .expect("create");
    let updated = repo
        .update(
            created.id,
            &TrackUpdate {
                title: Some("Karma Police (Remaster)".to_owned()),
                duration_ms: Some(Some(262_000)),
            },
        )
        .await
        .expect("update")
        .expect("some");
    assert_eq!("Karma Police (Remaster)", updated.title);
    assert_eq!(Some(262_000), updated.duration_ms);
    assert_eq!(created.track_number, updated.track_number);
}

async fn tracks_without_length(storage: &Storage) -> (i64, i64) {
    const RECORDING_3: &str = "c5e2f0e7-7e2a-4b1e-9f1a-000000000003";
    let artist_id = seed_artist(storage, ARTIST_MB, "Radiohead").await;
    let monitored = seed_album(storage, artist_id, ALBUM_MB, "OK Computer").await;
    let unmonitored = storage
        .albums()
        .create(&NewAlbum {
            monitored: false,
            ..new_album(artist_id, SECOND_ALBUM_MB, "Kid A")
        })
        .await
        .expect("create the unmonitored album")
        .id;
    let lengthless = |album_id, recording, number, title| NewTrack {
        duration_ms: None,
        ..new_track(album_id, Some(recording), 1, number, title)
    };
    for track in [
        lengthless(monitored, RECORDING_2, 1, "Airbag"),
        lengthless(monitored, TRACK_MB, 2, "Paranoid Android"),
        lengthless(unmonitored, RECORDING_3, 1, "Everything in Its Right Place"),
        new_track(unmonitored, Some(TRACK_MB), 1, 2, "Paranoid Android"),
    ] {
        storage
            .tracks()
            .create(&track)
            .await
            .expect("create a track");
    }
    (monitored, unmonitored)
}

#[tokio::test]
async fn recordings_without_length_are_those_of_monitored_albums_newest_first() {
    let TestStorage { storage, dir: _dir } = storage().await;
    tracks_without_length(&storage).await;

    let recordings = storage
        .tracks()
        .recordings_without_length()
        .await
        .expect("the recordings read");

    assert_eq!(
        vec![mbid(TRACK_MB), mbid(RECORDING_2)],
        recordings,
        "the monitored album's two lengthless recordings, the newer track's first; the \
         unmonitored album's is left out",
    );
}

#[tokio::test]
async fn a_recording_length_fills_only_the_tracks_storing_none() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (monitored, unmonitored) = tracks_without_length(&storage).await;

    let filled = storage
        .tracks()
        .fill_recording_length(&mbid(TRACK_MB), 300_000)
        .await
        .expect("the length is written");
    let lengths = |album_id| {
        let storage = storage.clone();
        async move {
            storage
                .tracks()
                .by_album(album_id)
                .await
                .expect("the tracks read")
                .into_iter()
                .map(|track| (track.title, track.duration_ms))
                .collect::<Vec<_>>()
        }
    };

    assert_eq!(
        (
            1,
            vec![
                ("Airbag".to_owned(), None),
                ("Paranoid Android".to_owned(), Some(300_000)),
            ],
            vec![
                ("Everything in Its Right Place".to_owned(), None),
                ("Paranoid Android".to_owned(), Some(261_000)),
            ],
        ),
        (filled, lengths(monitored).await, lengths(unmonitored).await),
        "the recording's track with no length takes it; its track with a length keeps its own",
    );
}

#[tokio::test]
async fn track_delete_removes_the_row() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_album_for_tracks(&storage).await;
    let repo = storage.tracks();
    let created = repo
        .create(&new_track(album_id, None, 1, 5, "Karma Police"))
        .await
        .expect("create");
    repo.delete(created.id, at(5_000)).await.expect("delete");
    assert_eq!(None, repo.by_id(created.id).await.expect("by_id"));
}

struct TwoAlbums {
    // `OK Computer`.
    first: i64,
    // `Airbag EP`.
    second: i64,
}

async fn seed_two_albums(storage: &Storage) -> TwoAlbums {
    let artist_id = seed_artist(storage, ARTIST_MB, "Radiohead").await;
    TwoAlbums {
        first: seed_album(storage, artist_id, ALBUM_MB, "OK Computer").await,
        second: seed_album(storage, artist_id, ALBUM_MB_2, "Airbag EP").await,
    }
}

async fn store_file(storage: &Storage, track_id: i64, path: &str) -> i64 {
    storage
        .track_files()
        .insert(&new_track_file(track_id, path))
        .await
        .expect("seed file")
        .id
}

fn adoption(file_id: i64, from_track_id: i64, folder: &str, source: SourceTrack) -> FileAdoption {
    FileAdoption {
        file_id,
        from_track_id,
        folder: folder.to_owned(),
        source,
    }
}

fn planned(album_id: i64, number: u16, title: &str, adopt: Option<FileAdoption>) -> PlannedTrack {
    PlannedTrack {
        track: new_track(album_id, Some(RECORDING_2), 1, number, title),
        adopt,
    }
}

// `(disc, number, title)` of every track on `album_id`, in slot order.
async fn slots(storage: &Storage, album_id: i64) -> Vec<(u16, u16, String)> {
    storage
        .tracks()
        .by_album(album_id)
        .await
        .expect("album tracks")
        .into_iter()
        .map(|track| (track.disc_number, track.track_number, track.title))
        .collect()
}

async fn refresh_candidate_ids(storage: &Storage, artist_id: i64) -> Vec<i64> {
    storage
        .albums()
        .track_refresh_candidates(artist_id)
        .await
        .expect("refresh candidates")
        .into_iter()
        .map(|album| album.id)
        .collect()
}

async fn owner_of(storage: &Storage, file_id: i64) -> i64 {
    storage
        .track_files()
        .by_id(file_id)
        .await
        .expect("file lookup")
        .expect("the file exists")
        .track_id
}

async fn link_to_a_landed_grab(storage: &Storage, file_id: i64) -> i64 {
    let grab_id: i64 = sqlx::query_scalar(
        "INSERT INTO grab_history (release_id, title, download_client, status, grabbed_at)
         VALUES ('rid-airbag-ep', 'Airbag EP', 1, 'imported', 2000) RETURNING id",
    )
    .fetch_one(storage.pool().write())
    .await
    .expect("landed grab");
    sqlx::query("UPDATE track_files SET grab_id = ?1 WHERE id = ?2")
        .bind(grab_id)
        .bind(file_id)
        .execute(storage.pool().write())
        .await
        .expect("link the file to its grab");
    grab_id
}

// `(id, track_id, grab_id, imported_at)` of every track file, by id, read from the table itself.
async fn track_file_grab_links(storage: &Storage) -> Vec<(i64, i64, Option<i64>, i64)> {
    sqlx::query_as("SELECT id, track_id, grab_id, imported_at FROM track_files ORDER BY id")
        .fetch_all(storage.pool().read())
        .await
        .expect("track file grab links")
}

#[tokio::test]
async fn track_fill_album_inserts_only_into_free_slots_and_stamps_the_album() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let album_id = seed_album(&storage, artist_id, ALBUM_MB, "OK Computer").await;
    storage
        .tracks()
        .create(&new_track(album_id, Some(TRACK_MB), 1, 1, "Airbag"))
        .await
        .expect("the taken slot");

    let fill = storage
        .tracks()
        .fill_album(
            album_id,
            &[
                planned(album_id, 1, "Not Airbag", None),
                planned(album_id, 2, "Paranoid Android", None),
            ],
            at(5_000),
        )
        .await
        .expect("fill");

    assert_eq!(
        (
            AlbumFill {
                inserted: 1,
                relinked: 0,
            },
            vec![
                (1, 1, "Airbag".to_owned()),
                (1, 2, "Paranoid Android".to_owned()),
            ],
            Vec::<i64>::new(),
        ),
        (
            fill,
            slots(&storage, album_id).await,
            refresh_candidate_ids(&storage, artist_id).await,
        ),
        "only the free slot is filled, the taken one keeps its track, and the album is \
         stamped out of the refresh candidates",
    );
}

#[tokio::test]
async fn track_fill_album_moves_a_file_only_while_its_source_keeps_another() {
    const FOLDER: &str = "/data/music/Airbag EP";

    let TestStorage { storage, dir: _dir } = storage().await;
    let albums = seed_two_albums(&storage).await;
    let doubled = storage
        .tracks()
        .create(&new_track(albums.second, Some(RECORDING_2), 1, 1, "Lucky"))
        .await
        .expect("a track with two files")
        .id;
    let first_file = store_file(&storage, doubled, &format!("{FOLDER}/1-01 Lucky.flac")).await;
    let second_file = store_file(&storage, doubled, &format!("{FOLDER}/2-01 Lucky.flac")).await;

    let fill = storage
        .tracks()
        .fill_album(
            albums.second,
            &[
                planned(
                    albums.second,
                    2,
                    "Lucky (Unmixed)",
                    Some(adoption(
                        first_file,
                        doubled,
                        FOLDER,
                        SourceTrack::KeepsAFile,
                    )),
                ),
                planned(
                    albums.second,
                    3,
                    "Lucky (Again)",
                    Some(adoption(
                        second_file,
                        doubled,
                        FOLDER,
                        SourceTrack::KeepsAFile,
                    )),
                ),
            ],
            at(5_000),
        )
        .await
        .expect("fill");
    let new_slot = storage
        .tracks()
        .by_album(albums.second)
        .await
        .expect("slot lookup")
        .into_iter()
        .find(|track| (track.disc_number, track.track_number) == (1, 2))
        .expect("the filled slot")
        .id;

    assert_eq!(
        (
            AlbumFill {
                inserted: 2,
                relinked: 1,
            },
            new_slot,
            doubled,
        ),
        (
            fill,
            owner_of(&storage, first_file).await,
            owner_of(&storage, second_file).await,
        ),
        "a move that must keep a file on its source takes one of two files and refuses \
         the last",
    );
}

#[tokio::test]
async fn track_fill_album_may_empty_another_albums_track() {
    const FOLDER: &str = "/data/music/Airbag EP";

    let TestStorage { storage, dir: _dir } = storage().await;
    let albums = seed_two_albums(&storage).await;
    let lodger = storage
        .tracks()
        .create(&new_track(albums.first, Some(RECORDING_2), 1, 1, "Lucky"))
        .await
        .expect("the other album's track")
        .id;
    let only_file = store_file(&storage, lodger, &format!("{FOLDER}/02 Lucky.flac")).await;

    let fill = storage
        .tracks()
        .fill_album(
            albums.second,
            &[planned(
                albums.second,
                2,
                "Lucky",
                Some(adoption(only_file, lodger, FOLDER, SourceTrack::MayEmpty)),
            )],
            at(5_000),
        )
        .await
        .expect("fill");
    let new_slot = storage
        .tracks()
        .by_album(albums.second)
        .await
        .expect("slot lookup")
        .into_iter()
        .find(|track| (track.disc_number, track.track_number) == (1, 2))
        .expect("the filled slot")
        .id;
    let left_on_lodger = storage
        .track_files()
        .by_track(lodger)
        .await
        .expect("lodger files")
        .len();

    assert_eq!(
        (1, new_slot, 0),
        (
            fill.relinked,
            owner_of(&storage, only_file).await,
            left_on_lodger
        ),
        "a move allowed to empty its source takes the other album's only file",
    );
}

#[tokio::test]
async fn track_fill_album_moves_a_file_with_its_grab_link() {
    // The refill re-points a file row onto the slot it belongs to. The file
    // still came from the release that landed it, so the link moves with it.
    const FOLDER: &str = "/data/music/Airbag EP";

    let TestStorage { storage, dir: _dir } = storage().await;
    let albums = seed_two_albums(&storage).await;
    let lodger = storage
        .tracks()
        .create(&new_track(albums.first, Some(RECORDING_2), 1, 1, "Lucky"))
        .await
        .expect("the other album's track")
        .id;
    let only_file = store_file(&storage, lodger, &format!("{FOLDER}/02 Lucky.flac")).await;
    let grab_id = link_to_a_landed_grab(&storage, only_file).await;

    storage
        .tracks()
        .fill_album(
            albums.second,
            &[planned(
                albums.second,
                2,
                "Lucky",
                Some(adoption(only_file, lodger, FOLDER, SourceTrack::MayEmpty)),
            )],
            at(5_000),
        )
        .await
        .expect("fill");
    let new_slot = storage
        .tracks()
        .by_album(albums.second)
        .await
        .expect("slot lookup")
        .into_iter()
        .find(|track| (track.disc_number, track.track_number) == (1, 2))
        .expect("the filled slot")
        .id;

    assert_eq!(
        vec![(only_file, new_slot, Some(grab_id), 3_000)],
        track_file_grab_links(&storage).await,
        "a refill move re-points the row to its new track and keeps its grab link and \
         landing time",
    );
}

#[tokio::test]
async fn track_fill_album_leaves_a_file_outside_the_adoption_folder() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let albums = seed_two_albums(&storage).await;
    let lodger = storage
        .tracks()
        .create(&new_track(albums.first, Some(RECORDING_2), 1, 1, "Lucky"))
        .await
        .expect("the other album's track")
        .id;
    let moved_away = store_file(&storage, lodger, "/data/music/Airbag EP (1)/02 Lucky.flac").await;

    let fill = storage
        .tracks()
        .fill_album(
            albums.second,
            &[planned(
                albums.second,
                2,
                "Lucky",
                Some(adoption(
                    moved_away,
                    lodger,
                    "/data/music/Airbag EP",
                    SourceTrack::MayEmpty,
                )),
            )],
            at(5_000),
        )
        .await
        .expect("fill");

    assert_eq!(
        (
            AlbumFill {
                inserted: 1,
                relinked: 0,
            },
            lodger,
        ),
        (fill, owner_of(&storage, moved_away).await),
        "a file no longer under the planned folder stays where it is, though its slot \
         is filled",
    );
}

#[tokio::test]
async fn track_fill_album_writes_nothing_when_a_write_fails_and_the_retry_completes() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let first_album = seed_album(&storage, artist_id, ALBUM_MB, "OK Computer").await;
    let second_album = seed_album(&storage, artist_id, ALBUM_MB_2, "Airbag EP").await;
    let shared = storage
        .tracks()
        .create(&new_track(first_album, Some(RECORDING_2), 1, 1, "Lucky"))
        .await
        .expect("the multi-file track")
        .id;
    storage
        .track_files()
        .insert(&new_track_file(
            shared,
            "/data/music/OK Computer/01 Lucky.flac",
        ))
        .await
        .expect("own file");
    let surplus = storage
        .track_files()
        .insert(&new_track_file(
            shared,
            "/data/music/Airbag EP/02 Lucky.flac",
        ))
        .await
        .expect("surplus file")
        .id;
    let plan = [
        planned(
            second_album,
            2,
            "Lucky",
            Some(adoption(
                surplus,
                shared,
                "/data/music/Airbag EP",
                SourceTrack::KeepsAFile,
            )),
        ),
        planned(second_album, 3, "Subterranean Homesick Alien", None),
    ];
    // The pool enforces nothing that would fail a valid fill, so a trigger
    // aborts the second planned insert (the same fault cider-test-support arms
    // for the crates above storage).
    sqlx::query(
        "CREATE TRIGGER inject_fault_tracks BEFORE INSERT ON tracks \
         WHEN NEW.track_number = 3 BEGIN SELECT RAISE(ABORT, 'injected fault'); END",
    )
    .execute(storage.pool().write())
    .await
    .expect("arm the insert fault");

    let failed = storage
        .tracks()
        .fill_album(second_album, &plan, at(5_000))
        .await;
    let after_failure = (
        slots(&storage, second_album).await,
        owner_of(&storage, surplus).await,
        refresh_candidate_ids(&storage, artist_id).await,
    );
    sqlx::query("DROP TRIGGER inject_fault_tracks")
        .execute(storage.pool().write())
        .await
        .expect("disarm the insert fault");
    let retried = storage
        .tracks()
        .fill_album(second_album, &plan, at(6_000))
        .await
        .expect("the retry fills");

    assert_eq!(
        (
            true,
            (Vec::new(), shared, vec![second_album, first_album]),
            AlbumFill {
                inserted: 2,
                relinked: 1,
            },
            vec![
                (1, 2, "Lucky".to_owned()),
                (1, 3, "Subterranean Homesick Alien".to_owned()),
            ],
        ),
        (
            failed.is_err(),
            after_failure,
            retried,
            slots(&storage, second_album).await,
        ),
        "a failed fill writes no track, moves no file and leaves the album unstamped; \
         the retry then lands all of it",
    );
}

async fn seed_track(storage: &Storage) -> i64 {
    let album_id = seed_album_for_tracks(storage).await;
    storage
        .tracks()
        .create(&new_track(album_id, Some(TRACK_MB), 1, 5, "Karma Police"))
        .await
        .expect("create track")
        .id
}

fn new_track_file(track_id: i64, path: &str) -> NewTrackFile {
    new_track_file_at(track_id, path, Some(QualityTier::Flac), 41_000_000, 3_000)
}

#[tokio::test]
async fn record_landed_rolls_back_every_write_when_one_fails() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let first = seed_track(&storage).await;
    let album_id = storage
        .tracks()
        .by_id(first)
        .await
        .expect("by_id")
        .expect("the track")
        .album_id;
    let second = storage
        .tracks()
        .create(&new_track(album_id, None, 1, 6, "Fitter Happier"))
        .await
        .expect("create track")
        .id;
    storage
        .albums()
        .set_monitored(album_id, false)
        .await
        .expect("unmonitor");
    sqlx::query(
        "CREATE TRIGGER refuse_monitor BEFORE UPDATE OF monitored ON albums
         BEGIN SELECT RAISE(ABORT, 'monitor refused'); END",
    )
    .execute(storage.pool().write())
    .await
    .expect("fail the landing's last write");

    let recorded = storage
        .track_files()
        .record_landed(
            &[
                new_track_file(first, "/data/music/05 Karma Police.flac"),
                new_track_file(second, "/data/music/06 Fitter Happier.flac"),
            ],
            Some(album_id),
        )
        .await;
    let mut left = Vec::new();
    for track_id in [first, second] {
        left.push((
            storage
                .track_files()
                .by_track(track_id)
                .await
                .expect("files"),
            storage
                .track_history()
                .by_track(track_id)
                .await
                .expect("history"),
        ));
    }
    let monitored = storage
        .albums()
        .by_id(album_id)
        .await
        .expect("by_id")
        .expect("the album")
        .monitored;

    assert!(recorded.is_err(), "the refused monitor fails the landing");
    assert_eq!(
        (
            vec![(Vec::new(), Vec::new()), (Vec::new(), Vec::new())],
            false
        ),
        (left, monitored),
        "no file, history row or flag of the landing was kept",
    );
}

async fn copy_settled_events(storage: &Storage, album_id: i64) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT reason, detail FROM activity_event
          WHERE kind = 'copy_settled' AND subject_kind = 'album' AND subject_id = ?1 ORDER BY id",
    )
    .bind(album_id)
    .fetch_all(storage.pool().read())
    .await
    .expect("the events read")
}

#[tokio::test]
async fn a_settled_unit_replaces_a_file_and_records_what_it_did_on_disk() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let track_id = seed_track(&storage).await;
    let album_id = storage
        .tracks()
        .by_id(track_id)
        .await
        .expect("by_id")
        .expect("the track")
        .album_id;
    let mp3 = new_track_file_at(track_id, "/data/music/05 Karma Police.mp3", None, 9, 1_000);
    let replaced = storage.track_files().insert(&mp3).await.expect("insert");
    let flac = new_track_file(track_id, "/data/music/05 Karma Police.flac");

    let recorded = storage
        .track_files()
        .record_settled(&SettledUnit {
            album_id,
            landed: &[],
            replacements: &[Replacement {
                replaced,
                by: flac.clone(),
            }],
            relocations: &[],
            reassignments: &[],
            removals: &[],
            settled: &[
                CopySettled::Moved {
                    from: "/data/music/copy/05.flac".to_owned(),
                    to: flac.path.clone(),
                },
                CopySettled::Replaced {
                    replaced: mp3.path.clone(),
                    kept: flac.path.clone(),
                },
            ],
            monitors_album: false,
            at: at(5_000),
        })
        .await
        .expect("the unit records");
    let kinds: Vec<TrackHistoryKind> = storage
        .track_history()
        .by_track(track_id)
        .await
        .expect("history")
        .into_iter()
        .map(|row| row.kind)
        .collect();

    assert_eq!(
        (
            true,
            vec![flac.path.clone()],
            vec![TrackHistoryKind::Upgraded],
            vec![
                (
                    "moved".to_owned(),
                    "{\"from\":\"/data/music/copy/05.flac\",\"to\":\"/data/music/05 Karma Police.flac\"}"
                        .to_owned()
                ),
                (
                    "replaced".to_owned(),
                    "{\"from\":\"/data/music/05 Karma Police.mp3\",\"kept\":\"/data/music/05 Karma Police.flac\"}"
                        .to_owned()
                ),
            ],
        ),
        (
            recorded,
            storage
                .track_files()
                .by_track(track_id)
                .await
                .expect("files")
                .into_iter()
                .map(|file| file.path)
                .collect::<Vec<_>>(),
            kinds,
            copy_settled_events(&storage, album_id).await,
        ),
        "the better copy takes the track with an upgrade, and the move and the replace \
         are each kept as an event of the album",
    );
}

#[tokio::test]
async fn a_settled_unit_whose_replaced_row_changed_writes_nothing() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let track_id = seed_track(&storage).await;
    let album_id = storage
        .tracks()
        .by_id(track_id)
        .await
        .expect("by_id")
        .expect("the track")
        .album_id;
    let mp3 = new_track_file_at(track_id, "/data/music/05 Karma Police.mp3", None, 9, 1_000);
    let read = storage.track_files().insert(&mp3).await.expect("insert");
    storage
        .track_files()
        .relocate(&read, "/data/music/elsewhere.mp3", 9, None)
        .await
        .expect("the row moves meanwhile");
    let other = storage
        .tracks()
        .create(&new_track(album_id, None, 1, 6, "Fitter Happier"))
        .await
        .expect("create track")
        .id;

    let recorded = storage
        .track_files()
        .record_settled(&SettledUnit {
            album_id,
            landed: &[new_track_file(other, "/data/music/06 Fitter Happier.flac")],
            replacements: &[Replacement {
                replaced: read,
                by: new_track_file(track_id, "/data/music/05 Karma Police.flac"),
            }],
            relocations: &[],
            reassignments: &[],
            removals: &[],
            settled: &[CopySettled::RemovedCopy {
                copy: "/data/music/copy/06.flac".to_owned(),
                kept: "/data/music/06 Fitter Happier.flac".to_owned(),
            }],
            monitors_album: true,
            at: at(5_000),
        })
        .await
        .expect("the unit is refused, not failed");

    assert_eq!(
        (
            false,
            vec!["/data/music/elsewhere.mp3".to_owned()],
            0,
            Vec::new(),
        ),
        (
            recorded,
            storage
                .track_files()
                .by_track(track_id)
                .await
                .expect("files")
                .into_iter()
                .map(|file| file.path)
                .collect::<Vec<_>>(),
            storage
                .track_files()
                .by_track(other)
                .await
                .expect("files")
                .len(),
            copy_settled_events(&storage, album_id).await,
        ),
        "a replaced row that moved since it was read refuses the whole unit",
    );
}

#[tokio::test]
async fn a_settled_files_event_keeps_the_end_of_a_path_too_long_for_its_detail() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let track_id = seed_track(&storage).await;
    let album_id = storage
        .tracks()
        .by_id(track_id)
        .await
        .expect("by_id")
        .expect("the track")
        .album_id;
    let long = format!("/data/music/{}/05 Karma Police.flac", "deep/".repeat(400));

    storage
        .track_files()
        .record_settled(&SettledUnit {
            album_id,
            landed: &[],
            replacements: &[],
            relocations: &[],
            reassignments: &[],
            removals: &[],
            settled: &[CopySettled::RemovedCopy {
                copy: long.clone(),
                kept: long,
            }],
            monitors_album: false,
            at: at(5_000),
        })
        .await
        .expect("the unit records");
    let events = copy_settled_events(&storage, album_id).await;
    let detail: serde_json::Value = serde_json::from_str(&events[0].1).expect("the detail is JSON");

    assert_eq!(
        (true, true, true),
        (
            events[0].1.len() <= 2048,
            detail["from"].as_str().is_some_and(
                |from| from.starts_with('…') && from.ends_with("/05 Karma Police.flac")
            ),
            detail["kept"]
                .as_str()
                .is_some_and(|kept| kept.ends_with("/05 Karma Police.flac")),
        ),
        "the event fits its bound and still names the file",
    );
}

const RECORDING_A: &str = "c5e2f0e7-7e2a-4b1e-9f1a-00000000000a";
const RECORDING_B: &str = "c5e2f0e7-7e2a-4b1e-9f1a-00000000000b";
const ALBUM_MB_4: &str = "cccccccc-cccc-4ccc-8ccc-cccccccccccc";
const ALBUM_MB_5: &str = "dddddddd-dddd-4ddd-8ddd-dddddddddddd";
const ALBUM_MB_6: &str = "eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee";

struct Artists {
    merging: i64,
    other: i64,
}

struct Listing {
    album: i64,
    tracks: Vec<i64>,
}

async fn two_artists(storage: &Storage) -> Artists {
    let (root, quality, metadata) = artist_fixtures(storage).await;
    let mut ids = Vec::new();
    for (mb, name) in [
        (ARTIST_MB, "6th Borough Project"),
        (SECOND_ARTIST_MB, "Gong"),
    ] {
        ids.push(
            storage
                .artists()
                .create(&new_artist(mb, name, root, quality, metadata))
                .await
                .expect("artist")
                .id,
        );
    }
    Artists {
        merging: ids[0],
        other: ids[1],
    }
}

async fn album_listing(
    storage: &Storage,
    artist_id: i64,
    mb: &str,
    title: &str,
    recordings: &[Option<&str>],
) -> Listing {
    let album = seed_album(storage, artist_id, mb, title).await;
    let mut tracks = Vec::new();
    for (number, recording) in (1..).zip(recordings) {
        tracks.push(
            storage
                .tracks()
                .create(&new_track(album, *recording, 1, number, "Find Your Rhythm"))
                .await
                .expect("create track")
                .id,
        );
    }
    Listing { album, tracks }
}

#[tokio::test]
async fn one_work_pairs_are_the_albums_carrying_the_same_recordings_one_to_one() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let Artists {
        merging: artist,
        other,
    } = two_artists(&storage).await;
    let both = [Some(RECORDING_A), Some(RECORDING_B)];
    let first = album_listing(&storage, artist, ALBUM_MB, "Find Your Rhythm", &both).await;
    let second = album_listing(
        &storage,
        artist,
        SECOND_ALBUM_MB,
        "Find Your Rhythm (Remixes)",
        &[Some(RECORDING_B), Some(RECORDING_A)],
    )
    .await;
    album_listing(
        &storage,
        artist,
        THIRD_ALBUM_MB,
        "Find Your Rhythm EP",
        &both[..1],
    )
    .await;
    album_listing(
        &storage,
        artist,
        ALBUM_MB_2,
        "Find Your Rhythm (Bonus)",
        &[Some(RECORDING_A), Some(RECORDING_B), None],
    )
    .await;
    album_listing(
        &storage,
        artist,
        ALBUM_MB_3,
        "Find Your Rhythm (Twice)",
        &[Some(RECORDING_A), Some(RECORDING_A), Some(RECORDING_B)],
    )
    .await;
    album_listing(&storage, artist, ALBUM_MB_4, "Untracked", &[]).await;
    album_listing(&storage, artist, ALBUM_MB_5, "Untracked Too", &[]).await;
    album_listing(&storage, other, ALBUM_MB_6, "Find Your Rhythm", &both).await;

    assert_eq!(
        vec![OneWorkPair {
            lower: first.album,
            higher: second.album,
        }],
        storage
            .albums()
            .one_work_pairs(artist)
            .await
            .expect("the pairs read"),
        "only the two albums listing the same recordings one to one pair; a subset, a track \
         without a recording, a repeated recording, an empty album and another artist's \
         album never do",
    );
}

#[tokio::test]
async fn a_merged_album_s_open_grab_is_retired() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = two_artists(&storage).await.merging;
    let both = [Some(RECORDING_A), Some(RECORDING_B)];
    let survivor = album_listing(&storage, artist, ALBUM_MB, "Find Your Rhythm", &both)
        .await
        .album;
    let removed = album_listing(&storage, artist, SECOND_ALBUM_MB, "Find Your Rhythm", &both)
        .await
        .album;
    storage
        .albums()
        .set_monitored(survivor, false)
        .await
        .expect("the survivor is unmonitored");
    let rows = grab_rows::seed(&storage, &[album_target(removed), album_target(survivor)]).await;

    let merged = storage
        .albums()
        .merge_into(AlbumMerge {
            kept: survivor,
            removed,
        })
        .await
        .expect("the merge runs");

    assert_eq!(
        (
            true,
            grab_rows::after_delete(rows, &[album_target(removed)]),
            None,
            Some(true),
            Some(survivor),
            vec![mbid(SECOND_ALBUM_MB)],
        ),
        (
            merged,
            grab_rows::read_back(&storage).await,
            storage.albums().by_id(removed).await.expect("by_id"),
            storage
                .albums()
                .by_id(survivor)
                .await
                .expect("by_id")
                .map(|album| album.monitored),
            storage
                .albums()
                .holding(&mbid(SECOND_ALBUM_MB))
                .await
                .expect("holding")
                .map(|album| album.id),
            storage
                .albums()
                .deleted_release_groups(artist)
                .await
                .expect("the deleted groups"),
        ),
        "the merge retires and detaches the removed album's open grab, deletes it, records \
         its release group as held by the survivor and monitors the survivor",
    );
}

#[tokio::test]
async fn a_merge_is_refused_while_the_removed_album_holds_a_file() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let Artists {
        merging: artist,
        other,
    } = two_artists(&storage).await;
    let both = [Some(RECORDING_A), Some(RECORDING_B)];
    let survivor = album_listing(&storage, artist, ALBUM_MB, "Find Your Rhythm", &both)
        .await
        .album;
    let removed = album_listing(&storage, artist, SECOND_ALBUM_MB, "Find Your Rhythm", &both).await;
    let theirs = album_listing(&storage, other, THIRD_ALBUM_MB, "Find Your Rhythm", &both)
        .await
        .album;
    storage
        .track_files()
        .insert(&new_track_file(removed.tracks[1], "/data/music/B/02.flac"))
        .await
        .expect("the removed album holds a file");

    let refused = storage
        .albums()
        .merge_into(AlbumMerge {
            kept: survivor,
            removed: removed.album,
        })
        .await
        .expect("the merge runs");
    let elsewhere = storage
        .albums()
        .merge_into(AlbumMerge {
            kept: survivor,
            removed: theirs,
        })
        .await
        .expect("the merge runs");
    let removed = removed.album;

    assert_eq!(
        (false, false, true, Vec::<MbId>::new()),
        (
            refused,
            elsewhere,
            storage
                .albums()
                .by_id(removed)
                .await
                .expect("by_id")
                .is_some(),
            storage
                .albums()
                .deleted_release_groups(artist)
                .await
                .expect("the deleted groups"),
        ),
        "an album still holding a file, or another artist's album, is not merged and \
         nothing is written",
    );
}

#[derive(Debug, PartialEq, Eq)]
struct FileRow {
    id: i64,
    path: String,
    size_bytes: u64,
}

async fn file_rows(storage: &Storage, track_id: i64) -> Vec<FileRow> {
    storage
        .track_files()
        .by_track(track_id)
        .await
        .expect("files")
        .into_iter()
        .map(|file| FileRow {
            id: file.id,
            path: file.path,
            size_bytes: file.size_bytes,
        })
        .collect()
}

async fn history_kinds(storage: &Storage, track_id: i64) -> Vec<TrackHistoryKind> {
    storage
        .track_history()
        .by_track(track_id)
        .await
        .expect("history")
        .into_iter()
        .map(|row| row.kind)
        .collect()
}

#[tokio::test]
async fn a_settled_unit_takes_another_albums_files_onto_its_tracks_with_their_history() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = two_artists(&storage).await.merging;
    let both = [Some(RECORDING_A), Some(RECORDING_B)];
    let Listing {
        album: survivor,
        tracks: kept,
    } = album_listing(&storage, artist, ALBUM_MB, "Find Your Rhythm", &both).await;
    let merged = album_listing(&storage, artist, SECOND_ALBUM_MB, "Find Your Rhythm", &both)
        .await
        .tracks;
    storage
        .track_history()
        .insert(&NewTrackHistory {
            track_id: merged[0],
            kind: TrackHistoryKind::Imported,
            release_title: Some("/data/music/B/01.flac".to_owned()),
            created_at: at(100),
        })
        .await
        .expect("the moving file's import");
    let files = storage.track_files();
    files
        .insert(&new_track_file(kept[1], "/data/music/A/02.flac"))
        .await
        .expect("the survivor's file");
    let moving = files
        .insert(&new_track_file(merged[0], "/data/music/B/01.flac"))
        .await
        .expect("a file to move");
    let copy = files
        .insert(&new_track_file(merged[1], "/data/music/B/02.flac"))
        .await
        .expect("a copy");
    let moved = Reassignment {
        file: moving.clone(),
        track_id: kept[0],
        path: "/data/music/A/01.flac".to_owned(),
        size_bytes: 7,
    };
    let moved_event = [CopySettled::Moved {
        from: moving.path.clone(),
        to: moved.path.clone(),
    }];
    let unit = |removals| SettledUnit {
        album_id: survivor,
        landed: &[],
        replacements: &[],
        relocations: &[],
        reassignments: std::slice::from_ref(&moved),
        removals,
        settled: &moved_event,
        monitors_album: false,
        at: at(5_000),
    };

    let recorded = files
        .record_settled(&unit(std::slice::from_ref(&copy)))
        .await
        .expect("the unit runs");
    let stale = files
        .record_settled(&unit(&[]))
        .await
        .expect("the unit runs");

    assert_eq!(
        (
            (true, false),
            vec![FileRow {
                id: moving.id,
                path: moved.path.clone(),
                size_bytes: 7,
            }],
            vec![TrackHistoryKind::Imported],
            Vec::new(),
            Vec::new(),
            1,
        ),
        (
            (recorded, stale),
            file_rows(&storage, kept[0]).await,
            history_kinds(&storage, kept[0]).await,
            file_rows(&storage, merged[0]).await,
            file_rows(&storage, merged[1]).await,
            copy_settled_events(&storage, survivor).await.len(),
        ),
        "the moved file's row takes the survivor's track at its new path with its track's \
         history, the copy's row goes, and a reassignment of a row that changed since it \
         was read writes nothing",
    );
}

#[tokio::test]
async fn track_file_insert_round_trips_by_id() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let track_id = seed_track(&storage).await;
    let repo = storage.track_files();
    let created = repo
        .insert(&new_track_file(
            track_id,
            "/data/music/05 Karma Police.flac",
        ))
        .await
        .expect("insert");
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(created, loaded);
    assert_eq!(41_000_000, loaded.size_bytes);
    assert_eq!(Some(QualityTier::Flac), loaded.quality);
}

#[tokio::test]
async fn track_file_a_stored_grab_link_reads_back_through_every_read() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let track_id = seed_track(&storage).await;
    let grab_id = storage
        .grab_history()
        .insert(&NewGrab {
            external_id: Some("hash-ok-computer".to_owned()),
            status: GrabStatus::Imported,
            ..test_util::new_grab("rid-ok-computer", "Radiohead - OK Computer", 2_000)
        })
        .await
        .expect("grab")
        .id;
    let repo = storage.track_files();
    let created = repo
        .insert(&NewTrackFile {
            grab_id: Some(grab_id),
            ..new_track_file(track_id, "/data/music/05 Karma Police.flac")
        })
        .await
        .expect("insert");
    let stored: (Option<i64>, i64) =
        sqlx::query_as("SELECT grab_id, imported_at FROM track_files WHERE id = ?1")
            .bind(created.id)
            .fetch_one(storage.pool().read())
            .await
            .expect("raw read");

    let reads = vec![
        repo.by_id(created.id).await.expect("by_id"),
        repo.by_path(&created.path).await.expect("by_path"),
        repo.by_track(track_id).await.expect("by_track").pop(),
    ];
    assert_eq!(
        (
            (Some(grab_id), 3_000),
            Some(grab_id),
            vec![Some(created.clone()); 3]
        ),
        (stored, created.grab_id, reads),
        "the insert stores the grab link beside its landing time, returns it, and every \
         read decodes it",
    );
}

#[tokio::test]
async fn track_file_insert_writes_bareword_quality_not_json() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let track_id = seed_track(&storage).await;
    let created = storage
        .track_files()
        .insert(&new_track_file(track_id, "/data/music/hq.flac"))
        .await
        .expect("insert");
    // The scalar column holds the bareword `as_str` discriminant, not the
    // JSON-quoted serde form (`Flac`, never `"Flac"`) — the contract this fix
    // aligns with release_type / track_history.kind.
    let stored: String = sqlx::query_scalar("SELECT quality FROM track_files WHERE id = ?1")
        .bind(created.id)
        .fetch_one(storage.pool().read())
        .await
        .expect("read raw quality");
    assert_eq!("Flac", stored, "stored as the bareword as_str form");
    let loaded = storage
        .track_files()
        .by_id(created.id)
        .await
        .expect("by_id")
        .expect("some");
    assert_eq!(Some(QualityTier::Flac), loaded.quality, "and round-trips");
}

#[tokio::test]
async fn track_file_by_track_decodes_bareword_quality() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let track_id = seed_track(&storage).await;
    let created = storage
        .track_files()
        .insert(&new_track_file(track_id, "/data/music/bareword.mp3"))
        .await
        .expect("insert");
    // Force the stored quality to a bareword value the way the real (soak) data
    // holds it. The pre-fix serde_json decode rejected this with a Json error;
    // the parse-based decode accepts it.
    sqlx::query("UPDATE track_files SET quality = 'Mp3_320' WHERE id = ?1")
        .bind(created.id)
        .execute(storage.pool().write())
        .await
        .expect("rewrite bareword quality");
    let loaded = storage
        .track_files()
        .by_track(track_id)
        .await
        .expect("by_track");
    assert_eq!(
        Some(QualityTier::Mp3_320),
        loaded[0].quality,
        "a bareword scalar quality decodes back to its tier",
    );
}

#[tokio::test]
async fn track_file_by_path_finds_the_file() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let track_id = seed_track(&storage).await;
    let repo = storage.track_files();
    let created = repo
        .insert(&new_track_file(track_id, "/data/music/x.flac"))
        .await
        .expect("insert");
    let loaded = repo
        .by_path("/data/music/x.flac")
        .await
        .expect("by_path")
        .expect("some");
    assert_eq!(created.id, loaded.id);
    assert_eq!(None, repo.by_path("/nope.flac").await.expect("absent"));
}

#[tokio::test]
async fn track_file_duplicate_path_is_rejected() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let track_id = seed_track(&storage).await;
    let repo = storage.track_files();
    repo.insert(&new_track_file(track_id, "/dup.flac"))
        .await
        .expect("first");
    let err = repo.insert(&new_track_file(track_id, "/dup.flac")).await;
    assert!(
        err.is_err(),
        "UNIQUE path must reject a duplicate track file"
    );
}

#[tokio::test]
async fn track_file_by_track_lists_the_tracks_files() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let track_id = seed_track(&storage).await;
    let repo = storage.track_files();
    repo.insert(&new_track_file(track_id, "/a.flac"))
        .await
        .expect("a");
    repo.insert(&new_track_file(track_id, "/b.flac"))
        .await
        .expect("b");
    let listed = repo.by_track(track_id).await.expect("by_track");
    assert_eq!(2, listed.len());
}

#[tokio::test]
async fn track_file_ids_with_files_returns_only_backed_tracks() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_album_for_tracks(&storage).await;
    let tracks = storage.tracks();
    let with_file = tracks
        .create(&new_track(album_id, None, 1, 1, "backed"))
        .await
        .expect("track")
        .id;
    let without_file = tracks
        .create(&new_track(album_id, None, 1, 2, "bare"))
        .await
        .expect("track")
        .id;
    // Two files on the one track must not duplicate it in the set.
    storage
        .track_files()
        .insert(&new_track_file(with_file, "/w/1.flac"))
        .await
        .expect("f1");
    storage
        .track_files()
        .insert(&new_track_file(with_file, "/w/2.flac"))
        .await
        .expect("f2");
    let backed = storage
        .track_files()
        .track_ids_with_files(&[with_file, without_file, 9_999])
        .await
        .expect("track_ids_with_files");
    assert!(backed.contains(&with_file));
    assert!(
        !backed.contains(&without_file),
        "a track with no file is absent"
    );
    assert!(!backed.contains(&9_999), "an unknown track is absent");
    assert_eq!(1, backed.len());
}

#[tokio::test]
async fn album_track_ids_with_files_lists_only_its_own_tracks_holding_a_file() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let albums = seed_two_albums(&storage).await;
    let tracks = storage.tracks();
    let backed = tracks
        .create(&new_track(albums.first, None, 1, 1, "backed"))
        .await
        .expect("track")
        .id;
    let bare = tracks
        .create(&new_track(albums.first, None, 1, 2, "bare"))
        .await
        .expect("track")
        .id;
    let other = tracks
        .create(&new_track(albums.second, None, 1, 1, "other"))
        .await
        .expect("track")
        .id;
    store_file(&storage, backed, "/w/1.flac").await;
    store_file(&storage, backed, "/w/2.flac").await;
    store_file(&storage, other, "/o/1.flac").await;
    let first = storage
        .track_files()
        .album_track_ids_with_files(albums.first)
        .await
        .expect("first album");
    assert_eq!(
        HashSet::from([backed]),
        first,
        "only the album's own track holding a file is listed"
    );
    assert!(!first.contains(&bare), "a track with no file is absent");
}

#[tokio::test]
async fn album_track_ids_with_files_of_an_album_holding_no_file_is_empty() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_album_for_tracks(&storage).await;
    storage
        .tracks()
        .create(&new_track(album_id, None, 1, 1, "bare"))
        .await
        .expect("track");
    let backed = storage
        .track_files()
        .album_track_ids_with_files(album_id)
        .await
        .expect("album_track_ids_with_files");
    assert!(backed.is_empty(), "an album holding no file lists no track");
}

#[tokio::test]
async fn track_file_ids_with_files_empty_input_returns_empty_set() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let backed = storage
        .track_files()
        .track_ids_with_files(&[])
        .await
        .expect("track_ids_with_files");
    assert!(backed.is_empty());
}

#[tokio::test]
async fn track_file_files_for_recording_lists_its_tracks_files_with_their_counts() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let albums = seed_two_albums(&storage).await;
    let tracks = storage.tracks();
    let doubled = tracks
        .create(&new_track(albums.first, Some(TRACK_MB), 1, 1, "Airbag"))
        .await
        .expect("a two-file track")
        .id;
    let single = tracks
        .create(&new_track(albums.second, Some(TRACK_MB), 1, 1, "Airbag"))
        .await
        .expect("a one-file track on the same recording")
        .id;
    let other = tracks
        .create(&new_track(albums.first, Some(RECORDING_2), 1, 2, "Lucky"))
        .await
        .expect("a track on another recording")
        .id;
    let own = store_file(&storage, doubled, "/data/music/OK Computer/01 Airbag.flac").await;
    let second = store_file(&storage, doubled, "/data/music/Airbag EP/01 Airbag.flac").await;
    let only = store_file(&storage, single, "/data/music/Airbag EP/1-01 Airbag.flac").await;
    store_file(&storage, other, "/data/music/OK Computer/02 Lucky.flac").await;

    let listed = storage
        .track_files()
        .files_for_recording(&mbid(TRACK_MB))
        .await
        .expect("files of the recording");

    let file = |file_id, track_id, album_id, path: &str, track_file_count| RecordingFile {
        file_id,
        track_id,
        album_id,
        path: path.to_owned(),
        track_file_count,
    };
    assert_eq!(
        vec![
            file(
                own,
                doubled,
                albums.first,
                "/data/music/OK Computer/01 Airbag.flac",
                2
            ),
            file(
                second,
                doubled,
                albums.first,
                "/data/music/Airbag EP/01 Airbag.flac",
                2
            ),
            file(
                only,
                single,
                albums.second,
                "/data/music/Airbag EP/1-01 Airbag.flac",
                1
            ),
        ],
        listed,
        "every file of every track carrying the recording, each with its track's file \
         count, and no file of another recording",
    );
}

#[tokio::test]
async fn track_file_own_file_paths_lists_each_tracks_lowest_id_file_in_slot_order() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = seed_album_for_tracks(&storage).await;
    let tracks = storage.tracks();
    let second = tracks
        .create(&new_track(album_id, None, 1, 2, "Paranoid Android"))
        .await
        .expect("second slot")
        .id;
    let first = tracks
        .create(&new_track(album_id, None, 1, 1, "Airbag"))
        .await
        .expect("first slot")
        .id;
    tracks
        .create(&new_track(
            album_id,
            None,
            1,
            3,
            "Subterranean Homesick Alien",
        ))
        .await
        .expect("a slot without a file");
    let files = storage.track_files();
    for (track_id, path) in [
        (second, "/data/music/OK Computer/02 Paranoid Android.flac"),
        (second, "/data/music/Elsewhere/02 Paranoid Android.flac"),
        (first, "/data/music/OK Computer/01 Airbag.flac"),
    ] {
        files
            .insert(&new_track_file(track_id, path))
            .await
            .expect("seed file");
    }

    assert_eq!(
        vec![
            "/data/music/OK Computer/01 Airbag.flac".to_owned(),
            "/data/music/OK Computer/02 Paranoid Android.flac".to_owned(),
        ],
        files.own_file_paths(album_id).await.expect("own paths"),
        "each backed track contributes its lowest-id file, in slot order",
    );
}

#[tokio::test]
async fn track_file_own_files_under_a_folder_ignore_surplus_and_sibling_folders() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let albums = seed_two_albums(&storage).await;
    let tracks = storage.tracks();
    let first_track = tracks
        .create(&new_track(albums.first, Some(TRACK_MB), 1, 1, "Airbag"))
        .await
        .expect("first album track")
        .id;
    let second_track = tracks
        .create(&new_track(albums.second, None, 1, 1, "Airbag"))
        .await
        .expect("second album track")
        .id;
    for (track_id, path) in [
        (
            first_track,
            "/data/music/Radiohead/OK Computer/CD 01/01 Airbag.flac",
        ),
        (
            second_track,
            "/data/music/Radiohead/OK Computer (Deluxe)/01 Airbag.flac",
        ),
        (
            second_track,
            "/data/music/Radiohead/OK Computer/01 Airbag (copy).flac",
        ),
    ] {
        store_file(&storage, track_id, path).await;
    }
    let files = storage.track_files();

    assert_eq!(
        (
            vec![FolderOwnFile {
                album_id: albums.first,
                recording: Some(mbid(TRACK_MB)),
            }],
            Vec::new(),
        ),
        (
            files
                .own_files_under("/data/music/Radiohead/OK Computer")
                .await
                .expect("own files under the folder"),
            files
                .own_files_under("/data/music/Radiohead/Kid A")
                .await
                .expect("own files under an empty folder"),
        ),
        "an own file in a subfolder counts, with its album and recording; a surplus \
         file and a sibling folder sharing the name prefix do not",
    );
}

#[tokio::test]
async fn track_file_insert_with_unknown_track_violates_fk() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let err = storage
        .track_files()
        .insert(&new_track_file(9_999, "/orphan.flac"))
        .await;
    assert!(err.is_err(), "unknown track_id must violate the FK");
}

fn track_deleted(track_id: i64) -> NewTrackHistory {
    NewTrackHistory {
        track_id,
        kind: TrackHistoryKind::Deleted,
        release_title: None,
        created_at: at(4_000),
    }
}

async fn recorded_track_history(storage: &Storage, track_id: i64) -> Vec<NewTrackHistory> {
    storage
        .track_history()
        .by_track(track_id)
        .await
        .expect("history reads back")
        .into_iter()
        .map(|row| NewTrackHistory {
            track_id: row.track_id,
            kind: row.kind,
            release_title: row.release_title,
            created_at: row.created_at,
        })
        .collect()
}

#[tokio::test]
async fn track_file_delete_recorded_removes_the_row_and_records_history_and_blocklist() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let track_id = seed_track(&storage).await;
    let repo = storage.track_files();
    let file = repo
        .insert(&new_track_file(track_id, "/x.flac"))
        .await
        .expect("insert");
    let entry = NewBlocklistEntry {
        release_id: "rid-album".to_owned(),
        title: Some("Radiohead - OK Computer (1997) FLAC".to_owned()),
        target: None,
        reason: "deleted by operator".to_owned(),
        indexer: None,
        blocklisted_at: 4_000,
    };

    let matched = repo
        .delete_recorded(
            file.id,
            &file.path,
            file.grab_id,
            &track_deleted(track_id),
            Some(OnDelete::Reject(&Rejection::Release(entry.clone()))),
        )
        .await
        .expect("delete_recorded");

    assert!(matched, "the row the caller resolved matches");
    assert_eq!(
        None,
        repo.by_id(file.id).await.expect("by_id"),
        "the row is gone"
    );
    assert_eq!(
        vec![track_deleted(track_id)],
        recorded_track_history(&storage, track_id).await,
        "the delete is recorded",
    );
    let listed: Vec<NewBlocklistEntry> = storage
        .blocklist()
        .list()
        .await
        .expect("blocklist")
        .into_iter()
        .map(|stored| NewBlocklistEntry {
            release_id: stored.release_id,
            title: stored.title,
            target: stored.target,
            reason: stored.reason,
            indexer: stored.indexer,
            blocklisted_at: stored.blocklisted_at,
        })
        .collect();
    // Everything but the insert-assigned `id`.
    assert_eq!(vec![entry], listed, "the release is blocklisted");
}

#[tokio::test]
async fn only_a_track_delete_asking_for_another_copy_monitors_its_album() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let track_id = seed_track(&storage).await;
    let album_id = storage
        .tracks()
        .by_id(track_id)
        .await
        .expect("by_id")
        .expect("the track")
        .album_id;
    storage
        .albums()
        .set_monitored(album_id, false)
        .await
        .expect("unmonitor");
    let rejection = Rejection::Release(NewBlocklistEntry {
        release_id: "rid-album".to_owned(),
        title: None,
        target: None,
        reason: "deleted by operator".to_owned(),
        indexer: None,
        blocklisted_at: 4_000,
    });
    let repo = storage.track_files();

    let mut outcomes = Vec::new();
    for (path, asked) in [
        ("/x.flac", None),
        ("/x.flac", Some(OnDelete::Reject(&rejection))),
        // The row this one was read as is gone.
        ("/before.flac", Some(OnDelete::GetAnother(Some(&rejection)))),
        ("/x.flac", Some(OnDelete::GetAnother(None))),
    ] {
        let file = match repo.by_path("/x.flac").await.expect("by_path") {
            Some(kept) => kept,
            None => repo
                .insert(&new_track_file(track_id, "/x.flac"))
                .await
                .expect("insert"),
        };
        let matched = repo
            .delete_recorded(file.id, path, file.grab_id, &track_deleted(track_id), asked)
            .await
            .expect("delete_recorded");
        let monitored = storage
            .albums()
            .by_id(album_id)
            .await
            .expect("by_id")
            .expect("the album")
            .monitored;
        outcomes.push((matched, monitored));
    }

    assert_eq!(
        vec![(true, false), (true, false), (false, false), (true, true)],
        outcomes,
        "a plain delete, a blocklisting one and one whose row changed leave the album \
         unmonitored; asking for another copy monitors it",
    );
}

#[tokio::test]
async fn track_file_relocate_moves_the_row_it_was_read_as() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let track_id = seed_track(&storage).await;
    let repo = storage.track_files();
    let file = repo
        .insert(&new_track_file(track_id, "/music/copy/05 Karma Police.mp3"))
        .await
        .expect("insert");
    let to = "/music/Radiohead/OK Computer (1997)/05 - Karma Police.flac";

    let moved = repo
        .relocate(&file, to, 40_000_000, Some(QualityTier::Flac))
        .await
        .expect("relocate");

    assert_eq!(
        (
            true,
            Some(TrackFile {
                path: to.to_owned(),
                size_bytes: 40_000_000,
                quality: Some(QualityTier::Flac),
                ..file.clone()
            })
        ),
        (moved, repo.by_id(file.id).await.expect("by_id")),
        "the row keeps its id, track, landing time and grab link at its new path",
    );
}

#[tokio::test]
async fn track_file_relocate_changes_nothing_when_the_id_was_reused_or_relinked() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let track_id = seed_track(&storage).await;
    let repo = storage.track_files();
    let read = repo
        .insert(&new_track_file(track_id, "/music/a.flac"))
        .await
        .expect("insert");
    sqlx::query("DELETE FROM track_files WHERE id = ?1")
        .bind(read.id)
        .execute(storage.pool().write())
        .await
        .expect("the read row goes");
    let reused = repo
        .insert(&new_track_file(track_id, "/music/b.flac"))
        .await
        .expect("insert");
    let relinked = TrackFile {
        grab_id: Some(9_999),
        ..reused.clone()
    };
    let other_track = TrackFile {
        track_id: track_id + 1,
        ..reused.clone()
    };

    let mut moved = Vec::new();
    for stale in [&read, &relinked, &other_track] {
        moved.push(
            repo.relocate(stale, "/music/c.flac", 1, None)
                .await
                .expect("relocate"),
        );
    }

    assert_eq!(
        (read.id, vec![false; 3], Some(reused.clone())),
        (
            reused.id,
            moved,
            repo.by_id(reused.id).await.expect("by_id")
        ),
        "a row whose id now names another file, whose grab link changed, or that \
         another track owns, stays",
    );
}

#[tokio::test]
async fn track_file_delete_recorded_writes_nothing_when_the_rows_grab_link_changed() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let track_id = seed_track(&storage).await;
    let repo = storage.track_files();
    let file = repo
        .insert(&new_track_file(track_id, "/x.flac"))
        .await
        .expect("insert");
    let resolved = link_to_a_landed_grab(&storage, file.id).await;
    // Since the caller resolved the release from it, the row came to name
    // another grab.
    let relinked = link_to_a_landed_grab(&storage, file.id).await;

    let matched = repo
        .delete_recorded(
            file.id,
            &file.path,
            Some(resolved),
            &track_deleted(track_id),
            None,
        )
        .await
        .expect("delete_recorded");

    assert_eq!(
        (false, Some(Some(relinked)), Vec::<NewTrackHistory>::new()),
        (
            matched,
            repo.by_id(file.id)
                .await
                .expect("by_id")
                .map(|row| row.grab_id),
            recorded_track_history(&storage, track_id).await,
        ),
        "a row whose grab link changed matches nothing: it stays, and no history row \
         is written",
    );
}

#[tokio::test]
async fn track_file_delete_recorded_writes_nothing_when_the_resolved_row_is_stale() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let track_id = seed_track(&storage).await;
    let repo = storage.track_files();
    let file = repo
        .insert(&new_track_file(track_id, "/x.flac"))
        .await
        .expect("insert");

    // Since it was read, the id came to name another file, or another track's
    // file.
    for (path, owner) in [("/replaced.flac", track_id), ("/x.flac", track_id + 1)] {
        let matched = repo
            .delete_recorded(file.id, path, file.grab_id, &track_deleted(owner), None)
            .await
            .expect("delete_recorded");
        assert!(!matched, "{path} owned by track {owner} matches nothing");
    }

    assert_eq!(
        Some(file.clone()),
        repo.by_id(file.id).await.expect("by_id"),
        "the row stays",
    );
    assert!(
        recorded_track_history(&storage, track_id).await.is_empty(),
        "no stale delete is recorded",
    );
}

#[tokio::test]
async fn track_file_delete_vanished_removes_the_row_and_records_the_disappearance() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let track_id = seed_track(&storage).await;
    let repo = storage.track_files();
    let file = repo
        .insert(&new_track_file(track_id, "/x.flac"))
        .await
        .expect("insert");

    let matched = repo
        .delete_vanished(file.id, &file.path, track_id, at(4_000))
        .await
        .expect("delete_vanished");

    assert!(matched, "the row the caller read matches");
    assert_eq!(
        None,
        repo.by_id(file.id).await.expect("by_id"),
        "the row is gone"
    );
    assert_eq!(
        vec![NewTrackHistory {
            track_id,
            kind: TrackHistoryKind::Deleted,
            release_title: Some("file disappeared outside cider: /x.flac".to_owned()),
            created_at: at(4_000),
        }],
        recorded_track_history(&storage, track_id).await,
        "the disappearance is recorded",
    );
    assert!(
        storage
            .blocklist()
            .list()
            .await
            .expect("blocklist")
            .is_empty(),
        "a disappearance blocklists nothing",
    );
}

#[tokio::test]
async fn track_file_delete_vanished_records_nothing_on_a_track_another_file_still_backs() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let track_id = seed_track(&storage).await;
    let repo = storage.track_files();
    let gone = repo
        .insert(&new_track_file(track_id, "/x.flac"))
        .await
        .expect("insert");
    let kept = repo
        .insert(&new_track_file(track_id, "/y.flac"))
        .await
        .expect("a second file backs the track");

    let matched = repo
        .delete_vanished(gone.id, &gone.path, track_id, at(4_000))
        .await
        .expect("delete_vanished");

    assert!(matched, "the row the caller read matches");
    assert_eq!(
        vec![kept.clone()],
        repo.by_track(track_id).await.expect("by_track"),
        "only the vanished row is gone",
    );
    assert!(
        recorded_track_history(&storage, track_id).await.is_empty(),
        "a track another file still backs records no disappearance",
    );

    let matched = repo
        .delete_vanished(kept.id, &kept.path, track_id, at(5_000))
        .await
        .expect("delete_vanished");

    assert!(matched, "the last row matches");
    assert_eq!(
        vec![NewTrackHistory {
            track_id,
            kind: TrackHistoryKind::Deleted,
            release_title: Some("file disappeared outside cider: /y.flac".to_owned()),
            created_at: at(5_000),
        }],
        recorded_track_history(&storage, track_id).await,
        "the track's last file vanishing is recorded",
    );
}

#[tokio::test]
async fn track_file_delete_vanished_writes_nothing_when_the_read_row_is_stale() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let track_id = seed_track(&storage).await;
    let repo = storage.track_files();
    let file = repo
        .insert(&new_track_file(track_id, "/x.flac"))
        .await
        .expect("insert");

    // Since it was read, the id came to name another file, or another track's
    // file.
    for (path, owner) in [("/replaced.flac", track_id), ("/x.flac", track_id + 1)] {
        let matched = repo
            .delete_vanished(file.id, path, owner, at(4_000))
            .await
            .expect("delete_vanished");
        assert!(!matched, "{path} owned by track {owner} matches nothing");
    }

    assert_eq!(
        Some(file.clone()),
        repo.by_id(file.id).await.expect("by_id"),
        "the row stays",
    );
    assert!(
        recorded_track_history(&storage, track_id).await.is_empty(),
        "no stale disappearance is recorded",
    );
}

#[tokio::test]
async fn track_history_insert_round_trips_each_kind() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let track_id = seed_track(&storage).await;
    let repo = storage.track_history();
    for kind in TrackHistoryKind::ALL {
        let created = repo
            .insert(&NewTrackHistory {
                track_id,
                kind,
                release_title: Some(format!("release {kind}")),
                created_at: at(100),
            })
            .await
            .expect("insert");
        assert_eq!(kind, created.kind);
    }
    let listed = repo.by_track(track_id).await.expect("by_track");
    assert_eq!(TrackHistoryKind::ALL.len(), listed.len());
}

#[tokio::test]
async fn track_history_by_track_orders_newest_first() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let track_id = seed_track(&storage).await;
    let repo = storage.track_history();
    let older = repo
        .insert(&NewTrackHistory {
            track_id,
            kind: TrackHistoryKind::Grabbed,
            release_title: None,
            created_at: at(100),
        })
        .await
        .expect("older");
    let newer = repo
        .insert(&NewTrackHistory {
            track_id,
            kind: TrackHistoryKind::Imported,
            release_title: None,
            created_at: at(200),
        })
        .await
        .expect("newer");
    let listed = repo.by_track(track_id).await.expect("by_track");
    assert_eq!(vec![newer.id, older.id], vec![listed[0].id, listed[1].id]);
}

const DAY: i64 = 86_400;
const UTC_DAYS: DayOffset = DayOffset::of(Offset::UTC);

async fn album_with_tracks(
    storage: &Storage,
    artist_id: i64,
    mb: &str,
    count: u16,
) -> (i64, Vec<i64>) {
    let album = seed_album(storage, artist_id, mb, mb).await;
    let mut tracks = Vec::new();
    for number in 1..=count {
        let track = storage
            .tracks()
            .create(&new_track(album, None, 1, number, &format!("t{number}")))
            .await
            .expect("track");
        tracks.push(track.id);
    }
    (album, tracks)
}

async fn history_row(
    storage: &Storage,
    track_id: i64,
    kind: TrackHistoryKind,
    release: Option<&str>,
    secs: i64,
) {
    storage
        .track_history()
        .insert(&NewTrackHistory {
            track_id,
            kind,
            release_title: release.map(str::to_owned),
            created_at: at(secs),
        })
        .await
        .expect("history row");
}

fn line(
    album_id: i64,
    kind: TrackHistoryKind,
    release: Option<&str>,
    track_count: u32,
    secs: i64,
) -> HistoryLine {
    HistoryLine {
        album_id,
        kind,
        release_title: release.map(str::to_owned),
        note: None,
        track_count,
        at: at(secs),
    }
}

fn noted(
    album_id: i64,
    kind: TrackHistoryKind,
    note: FileNote,
    track_count: u32,
    secs: i64,
) -> HistoryLine {
    HistoryLine {
        note: Some(note),
        ..line(album_id, kind, None, track_count, secs)
    }
}

#[tokio::test]
async fn an_artists_history_lines_group_one_album_kind_release_and_day() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Lines").await;
    let (first, a) = album_with_tracks(&storage, artist, ALBUM_MB, 3).await;
    let (second, b) = album_with_tracks(&storage, artist, ALBUM_MB_2, 2).await;
    let grabbed = TrackHistoryKind::Grabbed;
    let day = 10 * DAY;
    for (track, secs) in [(a[0], 100), (a[1], 101), (a[2], 102), (a[0], 103)] {
        history_row(&storage, track, grabbed, Some("Rel X"), day + secs).await;
    }
    history_row(&storage, a[0], grabbed, Some("Rel Y"), day + 200).await;
    for track in [a[0], a[1]] {
        history_row(
            &storage,
            track,
            TrackHistoryKind::Failed,
            Some("Rel X"),
            day + 300,
        )
        .await;
    }
    for track in [b[0], b[1]] {
        history_row(&storage, track, grabbed, Some("Rel X"), day + 400).await;
    }
    history_row(&storage, a[2], grabbed, Some("Rel X"), day + DAY + 50).await;

    assert_eq!(
        vec![
            line(first, grabbed, Some("Rel X"), 1, day + DAY + 50),
            line(second, grabbed, Some("Rel X"), 2, day + 400),
            line(first, TrackHistoryKind::Failed, Some("Rel X"), 2, day + 300),
            line(first, grabbed, Some("Rel Y"), 1, day + 200),
            line(first, grabbed, Some("Rel X"), 3, day + 103),
        ],
        storage
            .track_history()
            .lines_by_artist(artist, 20, UTC_DAYS)
            .await
            .expect("lines"),
        "one line per album, kind, release and day, counting each track once, newest first",
    );
}

#[tokio::test]
async fn a_history_line_s_day_is_cut_at_the_offset_never_at_utc_midnight() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Late").await;
    let (album, tracks) = album_with_tracks(&storage, artist, ALBUM_MB, 3).await;
    let midnight = 10 * DAY;
    for (track, secs) in [
        (tracks[0], midnight - 9_000),
        (tracks[1], midnight - 5_400),
        (tracks[2], midnight + 1_800),
    ] {
        history_row(
            &storage,
            track,
            TrackHistoryKind::Grabbed,
            Some("Rel"),
            secs,
        )
        .await;
    }

    let two_hours_east = DayOffset::of(tz::offset(2));
    let expected = vec![
        line(
            album,
            TrackHistoryKind::Grabbed,
            Some("Rel"),
            2,
            midnight + 1_800,
        ),
        line(
            album,
            TrackHistoryKind::Grabbed,
            Some("Rel"),
            1,
            midnight - 9_000,
        ),
    ];
    let history = storage.track_history();
    assert_eq!(
        (expected.clone(), expected),
        (
            history
                .lines_by_album(album, 20, two_hours_east)
                .await
                .expect("the album's lines"),
            history
                .lines_by_artist(artist, 20, two_hours_east)
                .await
                .expect("the artist's lines"),
        ),
    );
}

#[tokio::test]
async fn an_import_line_counts_every_track_imported_that_day_whatever_its_path() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Imports").await;
    let (album, tracks) = album_with_tracks(&storage, artist, ALBUM_MB, 4).await;
    let day = 20 * DAY;
    for (i, track) in tracks.iter().enumerate() {
        let path = format!("/music/Imports/Album (2012)/0{} - t{}.flac", i + 1, i + 1);
        let secs = day + 60 * i64::try_from(i).expect("small index");
        history_row(
            &storage,
            *track,
            TrackHistoryKind::Imported,
            Some(&path),
            secs,
        )
        .await;
    }
    history_row(
        &storage,
        tracks[0],
        TrackHistoryKind::Imported,
        Some("/music/Imports/Album (2012)/01 - t1.mp3"),
        day + DAY,
    )
    .await;

    assert_eq!(
        vec![
            line(album, TrackHistoryKind::Imported, None, 1, day + DAY),
            line(album, TrackHistoryKind::Imported, None, 4, day + 180),
        ],
        storage
            .track_history()
            .lines_by_artist(artist, 20, UTC_DAYS)
            .await
            .expect("lines"),
        "an import line names no release (its rows store file paths) and counts the day's tracks",
    );
}

#[tokio::test]
async fn an_albums_upgrade_line_counts_every_track_upgraded_that_day_whatever_its_path() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Upgrades").await;
    let (album, tracks) = album_with_tracks(&storage, artist, ALBUM_MB, 3).await;
    for (secs, track) in (20 * DAY..).zip(&tracks) {
        history_row(
            &storage,
            *track,
            TrackHistoryKind::Upgraded,
            Some(&format!("/music/Upgrades/Album (2012)/{track}.flac")),
            secs,
        )
        .await;
    }

    assert_eq!(
        vec![line(
            album,
            TrackHistoryKind::Upgraded,
            None,
            3,
            20 * DAY + 2,
        )],
        storage
            .track_history()
            .lines_by_album(album, 20, UTC_DAYS)
            .await
            .expect("lines"),
    );
}

#[tokio::test]
async fn history_lines_are_newest_first_and_capped() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Capped").await;
    let (album, tracks) = album_with_tracks(&storage, artist, ALBUM_MB, 1).await;
    for n in 1..=5 {
        history_row(
            &storage,
            tracks[0],
            TrackHistoryKind::Grabbed,
            Some("Rel"),
            n * DAY,
        )
        .await;
    }

    assert_eq!(
        vec![
            line(album, TrackHistoryKind::Grabbed, Some("Rel"), 1, 5 * DAY),
            line(album, TrackHistoryKind::Grabbed, Some("Rel"), 1, 4 * DAY),
            line(album, TrackHistoryKind::Grabbed, Some("Rel"), 1, 3 * DAY),
        ],
        storage
            .track_history()
            .lines_by_artist(artist, 3, UTC_DAYS)
            .await
            .expect("lines"),
        "the newest lines, up to the cap",
    );
}

#[tokio::test]
async fn another_artists_rows_never_reach_the_lines() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, quality, metadata) = artist_fixtures(&storage).await;
    let mut artists = Vec::new();
    for (mb, name) in [(ARTIST_MB, "Mine"), (SECOND_ARTIST_MB, "Theirs")] {
        let artist = storage
            .artists()
            .create(&new_artist(mb, name, root, quality, metadata))
            .await
            .expect("artist");
        artists.push(artist.id);
    }
    let (mine, my_tracks) = album_with_tracks(&storage, artists[0], ALBUM_MB, 1).await;
    let (_theirs, their_tracks) = album_with_tracks(&storage, artists[1], ALBUM_MB_2, 1).await;
    history_row(
        &storage,
        my_tracks[0],
        TrackHistoryKind::Grabbed,
        Some("Mine"),
        DAY,
    )
    .await;
    history_row(
        &storage,
        their_tracks[0],
        TrackHistoryKind::Grabbed,
        Some("Theirs"),
        2 * DAY,
    )
    .await;

    let history = storage.track_history();
    assert_eq!(
        (
            vec![line(mine, TrackHistoryKind::Grabbed, Some("Mine"), 1, DAY)],
            Vec::new(),
        ),
        (
            history
                .lines_by_artist(artists[0], 20, UTC_DAYS)
                .await
                .expect("mine"),
            history
                .lines_by_artist(9_999, 20, UTC_DAYS)
                .await
                .expect("unknown"),
        ),
        "an artist's lines hold only its own albums' rows; an unknown artist has none",
    );
}

#[tokio::test]
async fn an_albums_import_line_counts_every_track_imported_that_day_whatever_its_path() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Long").await;
    let (album, tracks) = album_with_tracks(&storage, artist, ALBUM_MB, 25).await;
    let day = 30 * DAY;
    for (i, track) in tracks.iter().enumerate() {
        let offset = i64::try_from(i).expect("small index");
        history_row(
            &storage,
            *track,
            TrackHistoryKind::Grabbed,
            Some("Long - Album [FLAC]"),
            day + offset,
        )
        .await;
        let path = format!("/music/Long/Album (2012)/{:02} - t{}.flac", i + 1, i + 1);
        history_row(
            &storage,
            *track,
            TrackHistoryKind::Imported,
            Some(&path),
            day + 1_000 + offset,
        )
        .await;
    }

    assert_eq!(
        vec![
            line(album, TrackHistoryKind::Imported, None, 25, day + 1_024),
            line(
                album,
                TrackHistoryKind::Grabbed,
                Some("Long - Album [FLAC]"),
                25,
                day + 24
            ),
        ],
        storage
            .track_history()
            .lines_by_album(album, 20, UTC_DAYS)
            .await
            .expect("lines"),
        "50 rows read as two lines: the imports name no release and every track counts",
    );
}

#[tokio::test]
async fn an_albums_lines_leave_out_the_artists_other_albums_and_are_capped() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Two").await;
    let (album, tracks) = album_with_tracks(&storage, artist, ALBUM_MB, 1).await;
    let (_other, other_tracks) = album_with_tracks(&storage, artist, ALBUM_MB_2, 1).await;
    for n in 1..=3 {
        history_row(
            &storage,
            tracks[0],
            TrackHistoryKind::Failed,
            Some("Rel"),
            n * DAY,
        )
        .await;
    }
    history_row(
        &storage,
        other_tracks[0],
        TrackHistoryKind::Grabbed,
        Some("Other"),
        4 * DAY,
    )
    .await;

    let history = storage.track_history();
    assert_eq!(
        (
            vec![
                line(album, TrackHistoryKind::Failed, Some("Rel"), 1, 3 * DAY),
                line(album, TrackHistoryKind::Failed, Some("Rel"), 1, 2 * DAY),
            ],
            Vec::new(),
        ),
        (
            history
                .lines_by_album(album, 2, UTC_DAYS)
                .await
                .expect("lines"),
            history
                .lines_by_album(9_999, 20, UTC_DAYS)
                .await
                .expect("unknown"),
        ),
        "the album's newest lines up to the cap, none of its artist's other albums",
    );
}

#[tokio::test]
async fn an_albums_conflict_and_vanished_rows_read_as_one_line_each_per_day() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Paths").await;
    let (album, tracks) = album_with_tracks(&storage, artist, ALBUM_MB, 3).await;
    let day = 40 * DAY;
    for (i, track) in tracks.iter().enumerate() {
        let offset = i64::try_from(i).expect("small index");
        let file = format!("/music/Paths/Album (2012)/0{} - t{}.flac", i + 1, i + 1);
        history_row(
            &storage,
            *track,
            TrackHistoryKind::Failed,
            Some(&format!("import conflict: {file} already exists")),
            day + offset,
        )
        .await;
        history_row(
            &storage,
            *track,
            TrackHistoryKind::Deleted,
            Some(&format!("file disappeared outside cider: {file}")),
            day + 100 + offset,
        )
        .await;
    }

    assert_eq!(
        vec![
            noted(
                album,
                TrackHistoryKind::Deleted,
                FileNote::Vanished,
                3,
                day + 102
            ),
            noted(
                album,
                TrackHistoryKind::Failed,
                FileNote::ImportConflict,
                3,
                day + 2
            ),
        ],
        storage
            .track_history()
            .lines_by_artist(artist, 20, UTC_DAYS)
            .await
            .expect("lines"),
        "a day's import conflicts and vanished files on one album read as one line each, \
         like its imports, not one line per track's path",
    );
}

#[tokio::test]
async fn an_album_holds_files_and_misses_a_wanted_track_whichever_tracks_hold_them() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Partly").await;
    let mut albums = Vec::new();
    for (case, (mb, held, optional)) in (0..).zip([
        (
            "a1b2c3d4-0000-4000-8000-000000000001",
            &[1_usize][..],
            &[][..],
        ),
        ("a1b2c3d4-0000-4000-8000-000000000002", &[2], &[2]),
        ("a1b2c3d4-0000-4000-8000-000000000003", &[1], &[2]),
        ("a1b2c3d4-0000-4000-8000-000000000004", &[1, 2], &[]),
        ("a1b2c3d4-0000-4000-8000-000000000005", &[], &[]),
    ]) {
        let (album, tracks) = album_with_tracks(&storage, artist, mb, 2).await;
        let marks: Vec<i64> = optional
            .iter()
            .map(|number: &usize| tracks[number - 1])
            .collect();
        storage
            .tracks()
            .mark_edition_extras(album, &marks, at(5))
            .await
            .expect("mark the optional tracks");
        for number in held {
            let path = format!("/music/{case}/{number}.flac");
            storage
                .track_files()
                .insert(&new_track_file(tracks[number - 1], &path))
                .await
                .expect("a file");
        }
        albums.push(album);
    }

    assert_eq!(
        vec![albums[0], albums[1]],
        storage
            .albums()
            .holding_files_missing_wanted()
            .await
            .expect("albums"),
        "a file on an optional track counts and an optional track without one does not; a full \
         album and one holding nothing are left out",
    );
}

#[tokio::test]
async fn only_the_operators_file_delete_marks_its_track_and_the_files_it_held() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Deletes").await;
    let (_album, tracks) = album_with_tracks(&storage, artist, ALBUM_MB, 5).await;
    let rows = [
        (tracks[0], TrackHistoryKind::Deleted, None, 10),
        (
            tracks[0],
            TrackHistoryKind::Imported,
            Some("/music/01.flac"),
            20,
        ),
        (
            tracks[0],
            TrackHistoryKind::Deleted,
            Some("file disappeared outside cider: /music/01.flac"),
            30,
        ),
        (
            tracks[1],
            TrackHistoryKind::Deleted,
            Some("file disappeared outside cider: /music/02.flac"),
            10,
        ),
        (
            tracks[1],
            TrackHistoryKind::Imported,
            Some("/music/02.flac"),
            5,
        ),
        (
            tracks[2],
            TrackHistoryKind::Failed,
            Some("import conflict: /music/03.flac already exists"),
            10,
        ),
        (
            tracks[3],
            TrackHistoryKind::Upgraded,
            Some("/music/04.flac"),
            10,
        ),
        (
            tracks[3],
            TrackHistoryKind::Failed,
            Some("a release that failed"),
            15,
        ),
        (tracks[3], TrackHistoryKind::Deleted, None, 20),
        (tracks[4], TrackHistoryKind::Deleted, None, 20),
    ];
    for (track, kind, note, at) in rows {
        history_row(&storage, track, kind, note, at).await;
    }

    assert_eq!(
        OperatorDeletes {
            tracks: BTreeSet::from([tracks[0], tracks[3], tracks[4]]),
            paths: BTreeSet::from(["/music/01.flac".to_owned(), "/music/04.flac".to_owned()]),
        },
        storage
            .track_history()
            .operator_deletes()
            .await
            .expect("deletes"),
        "an operator's delete counts whatever came after it, with each path an import or an \
         upgrade recorded on its track; a vanished file and a conflict count nothing",
    );
}

#[tokio::test]
async fn an_albums_own_conflict_and_vanished_rows_read_as_one_line_each_per_day() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Notes").await;
    let (album, tracks) = album_with_tracks(&storage, artist, ALBUM_MB, 3).await;
    let day = 50 * DAY;
    for (i, track) in tracks.iter().enumerate() {
        let offset = i64::try_from(i).expect("small index");
        let file = format!("/music/Notes/Album (2012)/0{} - t{}.flac", i + 1, i + 1);
        history_row(
            &storage,
            *track,
            TrackHistoryKind::Failed,
            Some(&format!("import conflict: {file} already exists")),
            day + offset,
        )
        .await;
        history_row(
            &storage,
            *track,
            TrackHistoryKind::Deleted,
            Some(&format!("file disappeared outside cider: {file}")),
            day + 100 + offset,
        )
        .await;
    }
    history_row(
        &storage,
        tracks[0],
        TrackHistoryKind::Failed,
        Some("Notes - Album [FLAC]"),
        day + 200,
    )
    .await;

    assert_eq!(
        vec![
            line(
                album,
                TrackHistoryKind::Failed,
                Some("Notes - Album [FLAC]"),
                1,
                day + 200
            ),
            noted(
                album,
                TrackHistoryKind::Deleted,
                FileNote::Vanished,
                3,
                day + 102
            ),
            noted(
                album,
                TrackHistoryKind::Failed,
                FileNote::ImportConflict,
                3,
                day + 2
            ),
        ],
        storage
            .track_history()
            .lines_by_album(album, 20, UTC_DAYS)
            .await
            .expect("lines"),
        "the album's conflicts and vanished files read as one line each that names no release, \
         apart from a failed grab of a release on the same day",
    );
}

#[tokio::test]
async fn a_grabbed_release_named_like_a_file_note_keeps_its_release() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Named").await;
    let (album, tracks) = album_with_tracks(&storage, artist, ALBUM_MB, 1).await;
    for (release, secs) in [
        ("import conflict: x already exists", DAY),
        ("file disappeared outside cider: y", 2 * DAY),
    ] {
        history_row(
            &storage,
            tracks[0],
            TrackHistoryKind::Grabbed,
            Some(release),
            secs,
        )
        .await;
    }

    assert_eq!(
        vec![
            line(
                album,
                TrackHistoryKind::Grabbed,
                Some("file disappeared outside cider: y"),
                1,
                2 * DAY
            ),
            line(
                album,
                TrackHistoryKind::Grabbed,
                Some("import conflict: x already exists"),
                1,
                DAY
            ),
        ],
        storage
            .track_history()
            .lines_by_album(album, 20, UTC_DAYS)
            .await
            .expect("lines"),
        "a note's lead marks a file note only on its own kind of row; a grab keeps its release",
    );
}

#[tokio::test]
async fn track_history_insert_with_unknown_track_violates_fk() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let err = storage
        .track_history()
        .insert(&NewTrackHistory {
            track_id: 9_999,
            kind: TrackHistoryKind::Imported,
            release_title: None,
            created_at: at(100),
        })
        .await;
    assert!(err.is_err(), "unknown track_id must violate the FK");
}

// Anchor the imported domain types so an unused-import lint does not mask a
// genuine surface gap while the implementation is still red.
#[allow(dead_code)]
fn _domain_types_referenced(
    _artist: Artist,
    _album: Album,
    _track: Track,
    _profile: MetadataProfile,
) {
}

#[tokio::test]
async fn the_artist_count_covers_the_whole_library() {
    let TestStorage { storage, dir: _dir } = storage().await;
    assert_eq!(0, storage.artists().count().await.expect("artist count"));

    seed_artist(&storage, ARTIST_MB, "Counted").await;

    assert_eq!(1, storage.artists().count().await.expect("artist count"));
}

// allow-reason: a test-fixture builder taking one album's shape inline; grouping the four shape fields into a struct only relocates the arity to the single call site.
#[allow(clippy::too_many_arguments)]
async fn seed_album_shaped(
    storage: &Storage,
    artist_id: i64,
    mb: &str,
    title: &str,
    released_at: Option<Timestamp>,
    monitored: bool,
    track_count: u16,
    filed_track_count: u16,
) -> i64 {
    let album_id = storage
        .albums()
        .create(&NewAlbum {
            artist_id,
            mb_id: Some(mbid(mb)),
            title: title.to_owned(),
            release_type: ReleaseType::Album,
            released_at,
            monitored,
        })
        .await
        .expect("create shaped album")
        .id;
    for n in 0..track_count {
        let track = storage
            .tracks()
            .create(&new_track(
                album_id,
                None,
                1,
                n + 1,
                &format!("{title} {n}"),
            ))
            .await
            .expect("create track");
        if n < filed_track_count {
            storage
                .track_files()
                .insert(&new_track_file(
                    track.id,
                    &format!("/data/music/{title}-{n}.flac"),
                ))
                .await
                .expect("insert track file");
        }
    }
    album_id
}

// An album holding four tracks — `1-1` filed, `1-2`, `1-3` and `1-4` file-less — whose `1-3` and `1-4` the track refresh found off the standard edition.
struct EditionAlbum {
    album_id: i64,
    filed: i64,
    wanted: i64,
    extra: i64,
    rewanted: i64,
}

async fn seed_edition_album(storage: &Storage) -> EditionAlbum {
    let album_id = seed_album_for_tracks(storage).await;
    let tracks = storage.tracks();
    let create = async |number: u16, title: &str| {
        tracks
            .create(&new_track(album_id, None, 1, number, title))
            .await
            .expect("track")
            .id
    };
    let filed = create(1, "Airbag").await;
    let wanted = create(2, "Paranoid Android").await;
    let extra = create(3, "Polyethylene").await;
    let rewanted = create(4, "Pearly").await;
    storage
        .track_files()
        .insert(&new_track_file(filed, "/data/music/ok/01.flac"))
        .await
        .expect("file");
    EditionAlbum {
        album_id,
        filed,
        wanted,
        extra,
        rewanted,
    }
}

async fn edition_candidate_ids(storage: &Storage, artist_id: i64) -> Vec<i64> {
    storage
        .albums()
        .edition_judge_candidates(artist_id)
        .await
        .expect("edition candidates")
        .into_iter()
        .map(|album| album.id)
        .collect()
}

#[tokio::test]
async fn mark_edition_extras_marks_only_unmarked_file_less_tracks_of_the_album_and_stamps_it() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = seed_edition_album(&storage).await;
    let other_album = seed_album(
        &storage,
        storage
            .albums()
            .by_id(album.album_id)
            .await
            .expect("album")
            .expect("album exists")
            .artist_id,
        ALBUM_MB_2,
        "Kid A",
    )
    .await;
    let other_track = storage
        .tracks()
        .create(&new_track(other_album, None, 1, 1, "Everything"))
        .await
        .expect("track")
        .id;
    let tracks = storage.tracks();
    tracks
        .mark_edition_extras(album.album_id, &[album.rewanted], at(10))
        .await
        .expect("first mark");
    assert!(
        tracks
            .set_edition_extra(
                album.album_id,
                album.rewanted,
                cider_core::EditionExtra::Wanted
            )
            .await
            .expect("re-want"),
        "a marked track takes the operator's choice",
    );

    let marked = tracks
        .mark_edition_extras(
            album.album_id,
            &[album.filed, album.extra, album.rewanted, other_track],
            at(20),
        )
        .await
        .expect("mark");

    assert_eq!(
        (
            vec![album.extra],
            std::collections::HashMap::from([
                (album.extra, cider_core::EditionExtra::Optional),
                (album.rewanted, cider_core::EditionExtra::Wanted),
            ]),
            std::collections::HashMap::new(),
        ),
        (
            marked,
            tracks.edition_extras(album.album_id).await.expect("marks"),
            tracks
                .edition_extras(other_album)
                .await
                .expect("other marks"),
        ),
        "only the unmarked file-less track of the album is marked: never a filed track, \
         never a track the operator wanted again, never another album's track",
    );
}

#[tokio::test]
async fn edition_candidates_are_the_refreshed_monitored_albums_with_tracks_until_judged() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = seed_edition_album(&storage).await;
    let artist_id = storage
        .albums()
        .by_id(album.album_id)
        .await
        .expect("album")
        .expect("album exists")
        .artist_id;
    let albums = storage.albums();
    let unrefreshed = seed_album(&storage, artist_id, ALBUM_MB_2, "Unrefreshed").await;
    storage
        .tracks()
        .create(&new_track(unrefreshed, None, 1, 1, "Track"))
        .await
        .expect("track");
    let unmonitored = albums
        .create(&NewAlbum {
            monitored: false,
            ..new_album(artist_id, ALBUM_MB_3, "Unmonitored")
        })
        .await
        .expect("album")
        .id;
    storage
        .tracks()
        .create(&new_track(unmonitored, None, 1, 1, "Track"))
        .await
        .expect("track");
    let track_less = seed_album(
        &storage,
        artist_id,
        "cccccccc-cccc-4ccc-8ccc-cccccccccccc",
        "Track-less",
    )
    .await;
    for id in [album.album_id, unmonitored, track_less] {
        albums
            .mark_tracks_refreshed(id, at(5))
            .await
            .expect("stamp");
    }

    let before = edition_candidate_ids(&storage, artist_id).await;
    storage
        .tracks()
        .mark_edition_extras(album.album_id, &[], at(30))
        .await
        .expect("stamp judged");

    assert_eq!(
        (vec![album.album_id], Vec::<i64>::new()),
        (before, edition_candidate_ids(&storage, artist_id).await),
        "a refreshed, monitored album holding tracks is a candidate until judged; an \
         unrefreshed, unmonitored or track-less one never is",
    );
}

#[tokio::test]
async fn wanted_without_file_lists_only_wanted_tracks_holding_no_file() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = seed_edition_album(&storage).await;
    let tracks = storage.tracks();
    tracks
        .mark_edition_extras(album.album_id, &[album.extra, album.rewanted], at(10))
        .await
        .expect("mark");
    tracks
        .set_edition_extra(
            album.album_id,
            album.rewanted,
            cider_core::EditionExtra::Wanted,
        )
        .await
        .expect("re-want");

    let without_file: Vec<i64> = tracks
        .wanted_without_file(album.album_id)
        .await
        .expect("wanted tracks without a file")
        .into_iter()
        .map(|track| track.id)
        .collect();

    assert_eq!(
        vec![album.wanted, album.rewanted],
        without_file,
        "the filed track and the optional one are left out, the rest keep track order",
    );
}

#[tokio::test]
async fn album_file_counts_count_the_wanted_and_optional_tracks_holding_no_file() {
    #[derive(Debug, PartialEq, Eq)]
    struct CountReads {
        total: usize,
        has_wanted_tracks: bool,
        all_wanted_filed: bool,
        optional_missing: u32,
    }

    let TestStorage { storage, dir: _dir } = storage().await;
    let album = seed_edition_album(&storage).await;
    let artist_id = storage
        .albums()
        .by_id(album.album_id)
        .await
        .expect("album")
        .expect("album exists")
        .artist_id;
    let empty = seed_album(
        &storage,
        artist_id,
        "cccccccc-cccc-4ccc-8ccc-cccccccccccc",
        "Track-less",
    )
    .await;
    let tracks = storage.tracks();
    tracks
        .mark_edition_extras(album.album_id, &[album.extra], at(10))
        .await
        .expect("mark");

    let reads = |counts: AlbumFileCounts| CountReads {
        total: counts.total,
        has_wanted_tracks: counts.has_wanted_tracks(),
        all_wanted_filed: counts.all_wanted_filed(),
        optional_missing: counts.optional_missing,
    };
    let counts = (
        reads(
            tracks
                .album_file_counts(album.album_id)
                .await
                .expect("counts"),
        ),
        reads(tracks.album_file_counts(empty).await.expect("empty counts")),
    );

    assert_eq!(
        (
            CountReads {
                total: 4,
                has_wanted_tracks: true,
                all_wanted_filed: false,
                optional_missing: 1,
            },
            CountReads {
                total: 0,
                has_wanted_tracks: false,
                all_wanted_filed: true,
                optional_missing: 0,
            },
        ),
        counts,
        "the filed track counts toward the wanted tracks only, the optional one toward \
         the optional missing only, and an album with no tracks counts nothing",
    );
}

#[tokio::test]
async fn an_optional_track_counts_neither_toward_the_wanted_tracks_nor_the_album_facets() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = seed_edition_album(&storage).await;
    let tracks = storage.tracks();
    tracks
        .mark_edition_extras(album.album_id, &[album.extra, album.rewanted], at(10))
        .await
        .expect("mark");
    tracks
        .set_edition_extra(
            album.album_id,
            album.rewanted,
            cider_core::EditionExtra::Wanted,
        )
        .await
        .expect("re-want");

    let wanted: Vec<i64> = tracks
        .wanted_by_album(album.album_id)
        .await
        .expect("wanted tracks")
        .into_iter()
        .map(|track| track.id)
        .collect();
    let facets = storage
        .albums()
        .list_track_facets_for_albums(&[album.album_id])
        .await
        .expect("facets");

    assert_eq!(
        (
            vec![album.filed, album.wanted, album.rewanted],
            Some(&AlbumTrackFacets {
                total: 3,
                have: 1,
                missing: 2,
            }),
        ),
        (wanted, facets.get(&album.album_id)),
        "the optional track drops out of the wanted tracks and the facets; the one the \
         operator wanted again counts",
    );
}

#[tokio::test]
async fn set_edition_extra_never_marks_a_track_on_the_standard_edition() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = seed_edition_album(&storage).await;
    let tracks = storage.tracks();
    tracks
        .mark_edition_extras(album.album_id, &[album.extra], at(10))
        .await
        .expect("mark");

    let outcomes = (
        tracks
            .set_edition_extra(
                album.album_id,
                album.wanted,
                cider_core::EditionExtra::Optional,
            )
            .await
            .expect("unmarked track"),
        tracks
            .set_edition_extra(9_999, album.extra, cider_core::EditionExtra::Wanted)
            .await
            .expect("wrong album"),
        tracks
            .set_edition_extra(
                album.album_id,
                album.extra,
                cider_core::EditionExtra::Wanted,
            )
            .await
            .expect("marked track"),
    );

    assert_eq!(
        (
            (false, false, true),
            std::collections::HashMap::from([(album.extra, cider_core::EditionExtra::Wanted)]),
        ),
        (
            outcomes,
            tracks.edition_extras(album.album_id).await.expect("marks")
        ),
        "only a marked track of the named album changes; an unmarked one stays unmarked",
    );
}

async fn facets_of(storage: &Storage, album_id: i64) -> Option<AlbumTrackFacets> {
    storage
        .albums()
        .list_track_facets_for_albums(&[album_id])
        .await
        .expect("facets")
        .get(&album_id)
        .copied()
}

#[tokio::test]
async fn track_facets_count_the_tracks_that_make_an_album_wanted_as_missing() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = seed_edition_album(&storage).await;
    storage
        .tracks()
        .mark_edition_extras(album.album_id, &[album.extra], at(10))
        .await
        .expect("mark");
    storage
        .track_files()
        .insert(&new_track_file(album.extra, "/data/music/ok/03.flac"))
        .await
        .expect("file");

    assert_eq!(
        Some(AlbumTrackFacets {
            total: 3,
            have: 1,
            missing: 2,
        }),
        facets_of(&storage, album.album_id).await,
        "an optional track counts in nothing, its file included, while another track is standard",
    );
}

#[tokio::test]
async fn an_album_whose_every_track_is_optional_counts_them_all_and_misses_none() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Extras").await;
    let (album, tracks) = album_with_tracks(&storage, artist, ALBUM_MB, 3).await;
    storage
        .tracks()
        .mark_edition_extras(album, &tracks, at(10))
        .await
        .expect("mark");
    let nothing_held = facets_of(&storage, album).await;
    storage
        .track_files()
        .insert(&new_track_file(tracks[0], "/data/music/extras/01.flac"))
        .await
        .expect("file");

    assert_eq!(
        (
            Some(AlbumTrackFacets {
                total: 3,
                have: 0,
                missing: 0,
            }),
            Some(AlbumTrackFacets {
                total: 3,
                have: 1,
                missing: 0,
            }),
        ),
        (nothing_held, facets_of(&storage, album).await),
    );
}

const MATCHER: MatcherVersion = MatcherVersion::new(6);

async fn judged_grab(
    storage: &Storage,
    album_id: i64,
    release: &str,
    status: GrabStatus,
) -> GrabRecord {
    let handle = format!("hash-{release}");
    let grab = storage
        .grab_history()
        .insert(&NewGrab {
            external_id: Some(handle.clone()),
            media_target: Some(album_target(album_id)),
            status,
            ..test_util::new_grab(release, "Radiohead - OK Computer", 2_000)
        })
        .await
        .expect("the grab");
    storage
        .grab_history()
        .stamp_matcher_version(1, &handle, album_id, MATCHER)
        .await
        .expect("the matcher's verdict is stamped");
    grab
}

async fn blocklist_grab(storage: &Storage, grab: &GrabRecord, kind: cider_storage::BlocklistKind) {
    let written = storage
        .blocklist()
        .insert_for_grab(
            grab,
            "completed download matched no track of its album",
            2_100,
            kind,
        )
        .await
        .expect("the entry is written");
    assert!(written, "the entry names a stored album");
}

const fn matcher_entry() -> cider_storage::BlocklistKind {
    cider_storage::BlocklistKind::Matcher { version: MATCHER }
}

async fn judged_release_ids(storage: &Storage, album_id: i64) -> Vec<String> {
    storage
        .grab_history()
        .judged_releases(album_id, MATCHER)
        .await
        .expect("the judged releases read")
        .into_iter()
        .map(|judged| judged.release_id)
        .collect()
}

async fn blocklisted_release_ids(storage: &Storage) -> Vec<String> {
    let mut ids: Vec<String> = storage
        .blocklist()
        .list()
        .await
        .expect("the blocklist reads")
        .into_iter()
        .map(|entry| entry.release_id)
        .collect();
    ids.sort_unstable();
    ids
}

// An album holding Airbag at 1-1, whose copy `rid-refused` the matcher refused
// track by track.
async fn album_with_a_refused_copy(storage: &Storage) -> i64 {
    let artist_id = seed_artist(storage, ARTIST_MB, "Radiohead").await;
    let album_id = seed_album(storage, artist_id, ALBUM_MB, "OK Computer").await;
    storage
        .tracks()
        .create(&new_track(album_id, Some(TRACK_MB), 1, 1, "Airbag"))
        .await
        .expect("the stored track");
    let refused = judged_grab(storage, album_id, "rid-refused", GrabStatus::Failed).await;
    blocklist_grab(storage, &refused, matcher_entry()).await;
    album_id
}

#[tokio::test]
async fn filling_an_albums_tracklist_forgets_the_copies_refused_for_it() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = album_with_a_refused_copy(&storage).await;

    storage
        .tracks()
        .fill_album(
            album_id,
            &[planned(album_id, 2, "Paranoid Android", None)],
            at(5_000),
        )
        .await
        .expect("the tracklist is filled");

    assert_eq!(
        (Vec::<String>::new(), Vec::<String>::new()),
        (
            judged_release_ids(&storage, album_id).await,
            blocklisted_release_ids(&storage).await,
        ),
        "the album's tracklist changed, so the copy refused for it is neither judged nor \
         blocklisted any more and the search may grab it again",
    );
}

#[tokio::test]
async fn a_fill_that_inserts_no_track_keeps_the_verdicts() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album_id = album_with_a_refused_copy(&storage).await;

    storage
        .tracks()
        .fill_album(album_id, &[planned(album_id, 1, "Airbag", None)], at(5_000))
        .await
        .expect("the fill runs");

    assert_eq!(
        (
            vec!["rid-refused".to_owned()],
            vec!["rid-refused".to_owned()]
        ),
        (
            judged_release_ids(&storage, album_id).await,
            blocklisted_release_ids(&storage).await,
        ),
        "the planned slot was taken, so the tracklist did not change and the refusal stands",
    );
}

#[tokio::test]
async fn populating_an_album_keeps_imported_verdicts_refusals_and_other_entries() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist_id = seed_artist(&storage, ARTIST_MB, "Radiohead").await;
    let album_id = seed_album(&storage, artist_id, ALBUM_MB, "OK Computer").await;
    let other_id = seed_album(&storage, artist_id, SECOND_ALBUM_MB, "Kid A").await;
    let refused = judged_grab(&storage, album_id, "rid-refused", GrabStatus::Failed).await;
    blocklist_grab(&storage, &refused, matcher_entry()).await;
    judged_grab(&storage, album_id, "rid-taken", GrabStatus::Imported).await;
    for (release, kind) in [
        ("rid-temporary", cider_storage::BlocklistKind::Temporary),
        ("rid-permanent", cider_storage::BlocklistKind::Permanent),
    ] {
        let failed = storage
            .grab_history()
            .insert(&NewGrab {
                external_id: Some(format!("hash-{release}")),
                media_target: Some(album_target(album_id)),
                status: GrabStatus::Failed,
                ..test_util::new_grab(release, "Radiohead - OK Computer", 2_000)
            })
            .await
            .expect("the failed grab");
        blocklist_grab(&storage, &failed, kind).await;
    }
    let elsewhere = judged_grab(&storage, other_id, "rid-other", GrabStatus::Failed).await;
    blocklist_grab(&storage, &elsewhere, matcher_entry()).await;
    storage
        .grab_refusals()
        .record(&cider_storage::NewGrabRefusal {
            release_id: "rid-declined".to_owned(),
            title: "Radiohead - OK Computer".to_owned(),
            target: Some(album_target(album_id)),
            indexer: None,
            reason: "the soulseek peer did not answer the folder listing".to_owned(),
            refused_at: 2_200,
        })
        .await
        .expect("the copy refused at its grab");

    let populated = storage
        .tracks()
        .populate_edition(
            album_id,
            &AlbumEdition::Standard,
            &[edition_track(1, 1, false)],
            at(5_000),
        )
        .await
        .expect("the album is populated");

    assert_eq!(
        (
            true,
            vec!["rid-taken".to_owned()],
            vec!["rid-other".to_owned()],
            vec![
                "rid-other".to_owned(),
                "rid-permanent".to_owned(),
                "rid-temporary".to_owned(),
            ],
            vec![album_id],
        ),
        (
            populated,
            judged_release_ids(&storage, album_id).await,
            judged_release_ids(&storage, other_id).await,
            blocklisted_release_ids(&storage).await,
            storage
                .grab_refusals()
                .newest_by_target(GrabTargetKind::Album)
                .await
                .expect("the refusals read")
                .iter()
                .map(|refusal| refusal.target.id)
                .collect::<Vec<_>>(),
        ),
        "only the matcher's refusal for this album goes: the copy it imported stays judged, \
         another album keeps its own verdict and entry, the temporary and permanent entries \
         and the copy refused at its grab stay",
    );
}

const REWRITE_RELEASE: &str = "24036e7c-ef22-40db-a688-d30f2b9f4b44";

fn edition_at(number: u16, title: &str, optional: bool) -> EditionTrack {
    EditionTrack {
        mb_id: None,
        disc_number: 1,
        track_number: number,
        title: title.to_owned(),
        duration_ms: None,
        optional,
    }
}

// An album populated with Airbag (1-1), Paranoid Android (1-2) and an optional
// Bonus (1-3) the operator wanted; Airbag holds a file and an import row.
struct ListedAlbum {
    id: i64,
    airbag: i64,
    paranoid: i64,
    bonus: i64,
}

async fn listed_album(storage: &Storage) -> ListedAlbum {
    let artist_id = seed_artist(storage, ARTIST_MB, "Radiohead").await;
    let id = seed_album(storage, artist_id, ALBUM_MB, "OK Computer").await;
    storage
        .tracks()
        .populate_edition(
            id,
            &AlbumEdition::Standard,
            &[
                edition_at(1, "Airbag", false),
                edition_at(2, "Paranoid Android", false),
                edition_at(3, "Bonus", true),
            ],
            at(1_000),
        )
        .await
        .expect("the album is populated");
    let tracks = storage
        .tracks()
        .by_album(id)
        .await
        .expect("the tracks read");
    let [airbag, paranoid, bonus] = [0, 1, 2].map(|index| tracks[index].id);
    storage
        .tracks()
        .set_edition_extra(id, bonus, EditionExtra::Wanted)
        .await
        .expect("the operator wants the bonus track");
    storage
        .track_files()
        .insert(&new_track_file(
            airbag,
            "/data/music/Radiohead/01 Airbag.flac",
        ))
        .await
        .expect("Airbag's file");
    storage
        .track_history()
        .insert(&NewTrackHistory {
            track_id: airbag,
            kind: TrackHistoryKind::Imported,
            release_title: Some("Radiohead - OK Computer".to_owned()),
            created_at: at(1_100),
        })
        .await
        .expect("Airbag's import row");
    ListedAlbum {
        id,
        airbag,
        paranoid,
        bonus,
    }
}

// Bonus and Airbag swap places, Paranoid Android goes and Lucky comes.
fn swap_rewrite(album: &ListedAlbum) -> EditionRewrite {
    EditionRewrite {
        edition: AlbumEdition::Release(mbid(REWRITE_RELEASE)),
        kept: vec![
            KeptTrack {
                id: album.airbag,
                to: edition_at(3, "Airbag", false),
            },
            KeptTrack {
                id: album.bonus,
                to: edition_at(1, "Bonus", true),
            },
        ],
        dropped: vec![album.paranoid],
        added: vec![edition_at(2, "Lucky", true)],
    }
}

async fn slots_with_marks(
    storage: &Storage,
    album_id: i64,
) -> Vec<(u16, String, Option<EditionExtra>)> {
    let marks = storage
        .tracks()
        .edition_extras(album_id)
        .await
        .expect("the marks read");
    storage
        .tracks()
        .by_album(album_id)
        .await
        .expect("the tracks read")
        .into_iter()
        .map(|track| {
            (
                track.track_number,
                track.title,
                marks.get(&track.id).copied(),
            )
        })
        .collect()
}

#[tokio::test]
async fn rewriting_an_edition_keeps_each_kept_tracks_row_files_and_history() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;
    let refused = judged_grab(&storage, album.id, "rid-refused", GrabStatus::Failed).await;
    blocklist_grab(&storage, &refused, matcher_entry()).await;

    let rewritten = storage
        .tracks()
        .rewrite_edition(album.id, &swap_rewrite(&album), at(5_000))
        .await
        .expect("the rewrite runs");
    let airbag = storage
        .tracks()
        .by_id(album.airbag)
        .await
        .expect("the track reads")
        .map(|track| (track.track_number, track.title));

    assert_eq!(
        (
            true,
            vec![
                (1, "Bonus".to_owned(), Some(EditionExtra::Wanted)),
                (2, "Lucky".to_owned(), Some(EditionExtra::Optional)),
                (3, "Airbag".to_owned(), None),
            ],
            Some((3, "Airbag".to_owned())),
            (1, 1),
            Some(AlbumEdition::Release(mbid(REWRITE_RELEASE))),
            HashMap::from([(album.id, at(5_000))]),
            (Vec::<String>::new(), Vec::<String>::new()),
        ),
        (
            rewritten,
            slots_with_marks(&storage, album.id).await,
            airbag,
            (
                storage
                    .track_files()
                    .by_track(album.airbag)
                    .await
                    .expect("Airbag's files read")
                    .len(),
                storage
                    .track_history()
                    .by_track(album.airbag)
                    .await
                    .expect("Airbag's history reads")
                    .len(),
            ),
            storage
                .albums()
                .edition(album.id)
                .await
                .expect("the edition reads"),
            storage
                .albums()
                .edition_judged_at(&[album.id])
                .await
                .expect("the stamps read"),
            (
                judged_release_ids(&storage, album.id).await,
                blocklisted_release_ids(&storage).await,
            ),
        ),
        "Airbag keeps its row, file and import at 1-3, the wanted Bonus stays wanted at \
         1-1, Paranoid Android goes, Lucky comes optional, the release is recorded and \
         stamped, and the copy refused for the old tracklist is forgotten",
    );
}

#[tokio::test]
async fn a_rewrite_planned_against_other_tracks_writes_nothing() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;
    let before = slots_with_marks(&storage, album.id).await;
    let mut dropping_a_filed_track = swap_rewrite(&album);
    dropping_a_filed_track.kept.remove(0);
    dropping_a_filed_track.dropped.push(album.airbag);
    let mut missing_a_track = swap_rewrite(&album);
    missing_a_track.dropped.clear();

    let rewritten = (
        storage
            .tracks()
            .rewrite_edition(album.id, &dropping_a_filed_track, at(5_000))
            .await
            .expect("the rewrite runs"),
        storage
            .tracks()
            .rewrite_edition(album.id, &missing_a_track, at(5_000))
            .await
            .expect("the rewrite runs"),
    );

    assert_eq!(
        ((false, false), before, Some(AlbumEdition::Standard)),
        (
            rewritten,
            slots_with_marks(&storage, album.id).await,
            storage
                .albums()
                .edition(album.id)
                .await
                .expect("the edition reads"),
        ),
        "a rewrite that would delete a track holding a file, or that does not account for \
         every stored track, leaves the album as it was",
    );
}

// A grab of album `album_id` at `status`, released as `release`, covering
// `tracks` with a file each.
async fn grab_covering(
    storage: &Storage,
    album_id: i64,
    release: &str,
    status: GrabStatus,
    tracks: &[i64],
) -> GrabRecord {
    let grab = storage
        .grab_history()
        .insert(&NewGrab {
            external_id: Some(format!("hash-{release}")),
            media_target: Some(album_target(album_id)),
            status,
            ..test_util::new_grab(release, "Various Artists - Late Night Tales", 2_000)
        })
        .await
        .expect("the grab");
    for (index, track_id) in tracks.iter().enumerate() {
        let file = format!("{:02} Paranoid Android.flac", index + 1);
        let coverage = storage
            .grab_tracks()
            .insert(&NewGrabTrack {
                grab_id: grab.id,
                track_id: *track_id,
                file: &file,
            })
            .await
            .expect("the coverage writes");
        assert_eq!(
            Coverage::Recorded,
            coverage,
            "the track is on the grab's album"
        );
    }
    grab
}

async fn covered(storage: &Storage, grab_id: i64) -> Vec<(Option<i64>, String)> {
    storage
        .grab_tracks()
        .for_grab(grab_id)
        .await
        .expect("the coverage reads")
        .into_iter()
        .map(|row| (row.track_id, row.file))
        .collect()
}

// When each failed grab ended, newest first.
async fn failure_times(storage: &Storage) -> Vec<i64> {
    let failures = ActivityFilter {
        kinds: ActivityKinds::new(vec![ActivityKind::Failed]),
        ..ActivityFilter::default()
    };
    storage
        .activity()
        .page(failures, None, 50)
        .await
        .expect("the failures read")
        .items
        .into_iter()
        .map(|failure| failure.at)
        .collect()
}

async fn grab_state(storage: &Storage, grab_id: i64) -> (GrabStatus, Option<String>) {
    storage
        .grab_history()
        .by_id(grab_id)
        .await
        .expect("the grab reads")
        .map(|grab| (grab.status, grab.failure_reason))
        .expect("the grab is kept")
}

#[tokio::test]
async fn coverage_records_the_selected_file() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;

    let grab = grab_covering(
        &storage,
        album.id,
        "rid-item",
        GrabStatus::Grabbed,
        &[album.paranoid],
    )
    .await;

    assert_eq!(
        vec![(Some(album.paranoid), "01 Paranoid Android.flac".to_owned())],
        covered(&storage, grab.id).await,
        "the item grab covers its track with the file it selected",
    );
}

#[tokio::test]
async fn coverage_naming_a_track_of_another_album_is_refused() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;
    let artist = storage
        .albums()
        .by_id(album.id)
        .await
        .expect("the album reads")
        .expect("the album exists")
        .artist_id;
    let other = seed_album(&storage, artist, SECOND_ALBUM_MB, "Kid A").await;
    let elsewhere = storage
        .tracks()
        .create(&new_track(
            other,
            None,
            1,
            1,
            "Everything In Its Right Place",
        ))
        .await
        .expect("the other album's track");
    let grab = grab_covering(&storage, album.id, "rid-item", GrabStatus::Grabbed, &[]).await;

    let coverage = storage
        .grab_tracks()
        .insert(&NewGrabTrack {
            grab_id: grab.id,
            track_id: elsewhere.id,
            file: "01 Everything In Its Right Place.flac",
        })
        .await
        .expect("the insert runs");

    assert_eq!(
        (Coverage::OffAlbum, Vec::new()),
        (coverage, covered(&storage, grab.id).await),
        "a grab of one album never covers another album's track",
    );
}

#[tokio::test]
async fn an_item_grab_covering_a_track_of_another_album_records_neither_the_grab_nor_its_coverage()
{
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;
    let artist = storage
        .albums()
        .by_id(album.id)
        .await
        .expect("the album reads")
        .expect("the album exists")
        .artist_id;
    let other = seed_album(&storage, artist, SECOND_ALBUM_MB, "Kid A").await;
    let elsewhere = storage
        .tracks()
        .create(&new_track(other, None, 1, 1, "Idioteque"))
        .await
        .expect("the other album's track");
    let grab = NewGrab {
        external_id: Some("hash-item".to_owned()),
        media_target: Some(album_target(album.id)),
        ..test_util::new_grab("rid-item", "Various Artists - Late Night Tales", 2_000)
    };

    let refused = storage
        .grab_tracks()
        .insert_item_grab(
            &grab,
            &[
                CoveredFile {
                    track_id: album.paranoid,
                    file: "02 Paranoid Android.flac".to_owned(),
                },
                CoveredFile {
                    track_id: elsewhere.id,
                    file: "08 Idioteque.flac".to_owned(),
                },
            ],
        )
        .await
        .expect("the off-album insert runs");
    let recorded = storage
        .grab_tracks()
        .insert_item_grab(
            &grab,
            &[CoveredFile {
                track_id: album.paranoid,
                file: "02 Paranoid Android.flac".to_owned(),
            }],
        )
        .await
        .expect("the on-album insert runs");

    let record = recorded.expect("a grab covering its own album's track is recorded");
    assert_eq!(
        (
            None,
            1,
            vec![(Some(album.paranoid), "02 Paranoid Android.flac".to_owned())]
        ),
        (
            refused,
            storage
                .grab_history()
                .list()
                .await
                .expect("the grab history reads")
                .len(),
            covered(&storage, record.id).await,
        ),
        "the refused grab left no row; the recorded one carries its coverage",
    );
}

#[tokio::test]
async fn a_track_delete_keeps_its_coverage_row_without_the_track() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;
    let open = grab_covering(
        &storage,
        album.id,
        "rid-open",
        GrabStatus::Grabbed,
        &[album.paranoid, album.bonus],
    )
    .await;
    let imported = grab_covering(
        &storage,
        album.id,
        "rid-imported",
        GrabStatus::Imported,
        &[album.paranoid],
    )
    .await;

    storage
        .tracks()
        .delete(album.paranoid, at(5_000))
        .await
        .expect("the track is deleted");

    assert_eq!(
        (
            vec![
                (None, "01 Paranoid Android.flac".to_owned()),
                (Some(album.bonus), "02 Paranoid Android.flac".to_owned()),
            ],
            vec![(None, "01 Paranoid Android.flac".to_owned())],
            (GrabStatus::Grabbed, None),
            (GrabStatus::Imported, None),
        ),
        (
            covered(&storage, open.id).await,
            covered(&storage, imported.id).await,
            grab_state(&storage, open.id).await,
            grab_state(&storage, imported.id).await,
        ),
        "each coverage row keeps its grab and file with no track, and a grab still covering \
         another track stays open",
    );
}

#[tokio::test]
async fn a_track_delete_retires_the_open_item_grab_it_leaves_covering_no_track() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;
    let item = grab_covering(
        &storage,
        album.id,
        "rid-item",
        GrabStatus::Grabbed,
        &[album.paranoid],
    )
    .await;
    let whole = grab_covering(&storage, album.id, "rid-album", GrabStatus::Grabbed, &[]).await;

    storage
        .tracks()
        .delete(album.paranoid, at(5_000))
        .await
        .expect("the track is deleted");

    assert_eq!(
        (
            (
                GrabStatus::Failed,
                Some(FailureReason::TrackDeleted.to_string())
            ),
            (GrabStatus::Grabbed, None),
            vec![5_000],
        ),
        (
            grab_state(&storage, item.id).await,
            grab_state(&storage, whole.id).await,
            failure_times(&storage).await,
        ),
        "the item grab ends failed when its track is deleted, and the album grab stays open",
    );
}

#[tokio::test]
async fn an_edition_rewrite_dropping_an_item_grab_s_track_retires_the_grab() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;
    let item = grab_covering(
        &storage,
        album.id,
        "rid-item",
        GrabStatus::Grabbed,
        &[album.paranoid],
    )
    .await;
    let whole = grab_covering(&storage, album.id, "rid-album", GrabStatus::Grabbed, &[]).await;

    let rewritten = storage
        .tracks()
        .rewrite_edition(album.id, &swap_rewrite(&album), at(5_000))
        .await
        .expect("the rewrite runs");
    let mut track_history = Vec::new();
    for track in [album.airbag, album.bonus] {
        track_history.extend(
            storage
                .track_history()
                .by_track(track)
                .await
                .expect("the history reads")
                .into_iter()
                .map(|row| row.kind),
        );
    }

    assert_eq!(
        (
            true,
            (
                GrabStatus::Failed,
                Some(FailureReason::TrackDeleted.to_string())
            ),
            (GrabStatus::Grabbed, None),
            vec![5_000],
            Vec::<BlocklistEntry>::new(),
            vec![TrackHistoryKind::Imported],
        ),
        (
            rewritten,
            grab_state(&storage, item.id).await,
            grab_state(&storage, whole.id).await,
            failure_times(&storage).await,
            storage
                .blocklist()
                .list()
                .await
                .expect("the blocklist reads"),
            track_history,
        ),
        "the rewrite that drops the item grab's only track ends that grab failed at the \
         rewrite, with no blocklist entry and no history row, and leaves the album grab open",
    );
}

#[tokio::test]
async fn an_item_grab_s_retirement_writes_no_blocklist_entry_of_any_kind() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;
    let item = grab_covering(
        &storage,
        album.id,
        "rid-item",
        GrabStatus::Grabbed,
        &[album.paranoid],
    )
    .await;
    let whole = grab_covering(&storage, album.id, "rid-album", GrabStatus::Grabbed, &[]).await;
    let mut written = Vec::new();
    for kind in [
        cider_storage::BlocklistKind::Temporary,
        matcher_entry(),
        cider_storage::BlocklistKind::Permanent,
    ] {
        written.push(
            storage
                .blocklist()
                .insert_for_grab(&item, "a reason", 5_000, kind)
                .await
                .expect("the blocklist write runs"),
        );
    }
    let album_grab = storage
        .blocklist()
        .insert_for_grab(&whole, "a reason", 5_000, matcher_entry())
        .await
        .expect("the blocklist write runs");

    assert_eq!(
        (vec![false; 3], true, vec!["rid-album".to_owned()]),
        (
            written,
            album_grab,
            storage
                .blocklist()
                .list()
                .await
                .expect("the blocklist reads")
                .into_iter()
                .map(|entry| entry.release_id)
                .collect::<Vec<_>>(),
        ),
        "an item grab's release is blocklisted for no kind, while an album grab's is",
    );
}

#[derive(Debug, PartialEq, Eq)]
struct RetiredItem {
    grab: (GrabStatus, Option<String>),
    blocklist_entries: usize,
    failed_track_rows: usize,
}

fn retired_by_a_title_delete() -> RetiredItem {
    RetiredItem {
        grab: (
            GrabStatus::Failed,
            Some(grab_rows::TITLE_DELETED.to_owned()),
        ),
        blocklist_entries: 0,
        failed_track_rows: 0,
    }
}

async fn retired_item_grab<F, Fut>(retire: F) -> RetiredItem
where
    F: FnOnce(Storage, i64, i64) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = two_artists(&storage).await.merging;
    let both = [Some(RECORDING_A), Some(RECORDING_B)];
    let kept = album_listing(&storage, artist, ALBUM_MB, "Find Your Rhythm", &both)
        .await
        .album;
    let removed = album_listing(&storage, artist, SECOND_ALBUM_MB, "Find Your Rhythm", &both).await;
    let item = grab_covering(
        &storage,
        removed.album,
        "rid-item",
        GrabStatus::Grabbed,
        &[removed.tracks[0]],
    )
    .await;
    retire(storage.clone(), kept, removed.album).await;
    let mut failed = 0;
    for track in storage
        .tracks()
        .by_album(kept)
        .await
        .expect("the tracks read")
    {
        failed += storage
            .track_history()
            .by_track(track.id)
            .await
            .expect("the history reads")
            .into_iter()
            .filter(|row| row.kind == TrackHistoryKind::Failed)
            .count();
    }
    RetiredItem {
        grab: grab_state(&storage, item.id).await,
        blocklist_entries: storage
            .blocklist()
            .list()
            .await
            .expect("the blocklist reads")
            .len(),
        failed_track_rows: failed,
    }
}

#[tokio::test]
async fn an_album_delete_retires_its_open_item_grab_with_no_blocklist_entry_or_failed_row() {
    let retired = retired_item_grab(|storage, _kept, removed| async move {
        storage
            .albums()
            .delete(removed)
            .await
            .expect("the album is deleted");
    })
    .await;

    assert_eq!(
        retired_by_a_title_delete(),
        retired,
        "a title delete retires the album's item grab as it retires any of its grabs",
    );
}

#[tokio::test]
async fn an_album_merge_retires_the_removed_album_s_item_grab_with_no_blocklist_entry_or_failed_row()
 {
    let retired = retired_item_grab(|storage, kept, removed| async move {
        let merged = storage
            .albums()
            .merge_into(AlbumMerge { kept, removed })
            .await
            .expect("the merge runs");
        assert!(merged, "the album that holds no file merges");
    })
    .await;

    assert_eq!(
        retired_by_a_title_delete(),
        retired,
        "the merge retires the removed album's item grab with no blocklist entry and no \
         Failed row",
    );
}

#[tokio::test]
async fn a_failed_item_grab_counts_its_album_among_the_titles_that_got_nothing() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;
    let item = grab_covering(
        &storage,
        album.id,
        "rid-item",
        GrabStatus::Grabbed,
        &[album.paranoid],
    )
    .await;
    storage
        .grab_history()
        .fail_by_id(
            item.id,
            "the download holds no copy of the wanted track",
            // A day after the album's own import.
            10 * DAY,
        )
        .await
        .expect("the item grab fails");

    assert_eq!(
        1,
        storage
            .activity()
            .titles_without_arrival_since(10 * DAY, UTC_DAYS)
            .await
            .expect("the count reads"),
    );
}

#[tokio::test]
async fn an_album_s_empty_search_count_counts_resets_and_reads_none_for_an_absent_album() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;
    let albums = storage.albums();
    let mut counts = vec![
        albums
            .empty_search_cycles(album.id)
            .await
            .expect("the count reads"),
    ];
    for _ in 0..2 {
        albums
            .count_empty_search_cycle(album.id)
            .await
            .expect("an empty search is counted");
    }
    counts.push(
        albums
            .empty_search_cycles(album.id)
            .await
            .expect("the count reads"),
    );
    albums
        .reset_empty_search_cycles(album.id)
        .await
        .expect("the count starts again");
    counts.push(
        albums
            .empty_search_cycles(album.id)
            .await
            .expect("the count reads"),
    );
    counts.push(
        albums
            .empty_search_cycles(album.id + 1)
            .await
            .expect("the count reads"),
    );

    assert_eq!(
        vec![Some(0), Some(2), Some(0), None],
        counts,
        "an album starts at no empty search, counts each, starts again at 0, and an album \
         the table does not hold reads as none",
    );
}

#[tokio::test]
async fn an_album_s_judged_releases_leave_out_its_item_grabs() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;
    judged_grab(&storage, album.id, "rid-album", GrabStatus::Failed).await;
    grab_covering(
        &storage,
        album.id,
        "rid-item",
        GrabStatus::Failed,
        &[album.paranoid],
    )
    .await;
    storage
        .grab_history()
        .stamp_matcher_version(1, "hash-rid-item", album.id, MATCHER)
        .await
        .expect("the item grab's verdict is stamped");

    let judged = storage
        .grab_history()
        .judged_releases(album.id, MATCHER)
        .await
        .expect("the judged releases read");

    assert_eq!(
        vec!["rid-album".to_owned()],
        judged
            .into_iter()
            .map(|release| release.release_id)
            .collect::<Vec<_>>(),
        "a verdict on an item grab says nothing about the album's whole search",
    );
}

#[tokio::test]
async fn an_item_grab_failure_does_not_back_the_album_off() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;
    let item = grab_covering(
        &storage,
        album.id,
        "rid-item",
        GrabStatus::Failed,
        &[album.paranoid],
    )
    .await;
    let whole = grab_covering(&storage, album.id, "rid-album", GrabStatus::Failed, &[]).await;
    let failure = |grab_id| AlbumEntry {
        release_title: "Various Artists - Late Night Tales",
        grab: EntryGrab::Linked(grab_id),
        created_at: at(3_000),
    };

    let item_rows = storage
        .track_history()
        .record_album(album.id, AlbumTracks::All, &failure(item.id))
        .await
        .expect("the item grab's failure is recorded");
    let item_streak = storage
        .track_history()
        .album_failures(album.id)
        .await
        .expect("the failures read");
    let album_rows = storage
        .track_history()
        .record_album(album.id, AlbumTracks::All, &failure(whole.id))
        .await
        .expect("the album grab's failure is recorded");

    assert_eq!(
        (0, ConsecutiveFailures::none(), 3),
        (item_rows, item_streak, album_rows),
        "a failed item grab writes no failure on the album's tracks, while a failed album \
         grab writes one on each",
    );
}

const NAME_TAKEN: &str = "another file holds the wanted track's name in its album's folder";
const FOURTEEN_DAYS: i64 = 14 * 24 * 3_600;

// An open item grab of `track` that its retirement ends failed at `ended`.
async fn failed_item_grab(
    storage: &Storage,
    album_id: i64,
    release: &str,
    track: i64,
    reason: &str,
    ended: i64,
) -> GrabRecord {
    let grab = grab_covering(storage, album_id, release, GrabStatus::Grabbed, &[track]).await;
    storage
        .grab_history()
        .fail_by_id(grab.id, reason, ended)
        .await
        .expect("the item grab is retired");
    grab
}

#[tokio::test]
async fn a_taken_name_backs_the_track_off() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;
    failed_item_grab(
        &storage,
        album.id,
        "rid-a",
        album.paranoid,
        NAME_TAKEN,
        3_000,
    )
    .await;
    let once = storage
        .grab_history()
        .item_failures(album.paranoid)
        .await
        .expect("the item failures read");
    failed_item_grab(
        &storage,
        album.id,
        "rid-b",
        album.paranoid,
        NAME_TAKEN,
        4_000,
    )
    .await;
    let twice = storage
        .grab_history()
        .item_failures(album.paranoid)
        .await
        .expect("the item failures read");

    assert_eq!(
        (
            Some(at(3_000 + 4 * 3_600)),
            Some(at(4_000 + 8 * 3_600)),
            ConsecutiveFailures::none(),
        ),
        (
            once.backoff_until(),
            twice.backoff_until(),
            storage
                .track_history()
                .album_failures(album.id)
                .await
                .expect("the album failures read"),
        ),
        "a grab retired for a taken name backs its track off 4 h, the second 8 h, and the \
         album not at all",
    );
}

#[tokio::test]
async fn item_failures_count_the_track_s_ended_item_grabs_since_its_last_import() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;
    for (release, ended) in [("rid-old", 2_500), ("rid-a", 3_000), ("rid-b", 3_000)] {
        failed_item_grab(
            &storage,
            album.id,
            release,
            album.paranoid,
            "the download holds no copy of the wanted track",
            ended,
        )
        .await;
    }
    failed_item_grab(
        &storage,
        album.id,
        "rid-other-track",
        album.bonus,
        "the download holds no copy of the wanted track",
        3_500,
    )
    .await;
    grab_covering(
        &storage,
        album.id,
        "rid-unended",
        GrabStatus::Failed,
        &[album.paranoid],
    )
    .await;
    storage
        .track_history()
        .insert(&NewTrackHistory {
            track_id: album.paranoid,
            kind: TrackHistoryKind::Imported,
            release_title: None,
            created_at: at(2_700),
        })
        .await
        .expect("an import between the failures");

    assert_eq!(
        ConsecutiveFailures::since(1, at(3_000)),
        storage
            .grab_history()
            .item_failures(album.paranoid)
            .await
            .expect("the item failures read"),
        "two grabs ended at one time count once, a failure before the track's last import, \
         another track's and one with no end time count none",
    );
}

#[tokio::test]
async fn a_song_s_download_imported_for_another_title_is_no_failure_of_its_release() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;
    failed_item_grab(
        &storage,
        album.id,
        "rid-tried",
        album.paranoid,
        "the download holds no copy of the wanted track",
        3_000,
    )
    .await;
    let untried = grab_covering(
        &storage,
        album.id,
        "rid-untried",
        GrabStatus::Grabbed,
        &[album.paranoid],
    )
    .await;
    let history = storage.grab_history();
    history
        .mark_imported_by_client_handle(
            untried.download_client,
            "hash-rid-untried",
            Some(album_target(album.id + 1)),
            4_000,
        )
        .await
        .expect("the download is imported for another album");

    assert_eq!(
        (
            GrabStatus::Failed,
            ConsecutiveFailures::since(1, at(3_000)),
            vec!["rid-tried".to_owned()],
        ),
        (
            history
                .by_id(untried.id)
                .await
                .expect("the grab reads")
                .expect("the grab")
                .status,
            history
                .item_failures(album.paranoid)
                .await
                .expect("the item failures read"),
            history
                .failed_item_releases(album.paranoid, 5_000)
                .await
                .expect("the failed item releases read"),
        ),
        "nobody tried the song's copy, so its next search may take it at once",
    );
}

#[tokio::test]
async fn an_open_album_grab_and_an_open_item_grab_are_told_apart() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;
    let read = |storage: Storage, track| async move {
        let history = storage.grab_history();
        (
            history
                .has_open_album_grab(album.id)
                .await
                .expect("the album grab reads"),
            history
                .has_open_item_grab(track)
                .await
                .expect("the item grab reads"),
        )
    };
    let before = read(storage.clone(), album.paranoid).await;
    grab_covering(
        &storage,
        album.id,
        "rid-item",
        GrabStatus::Grabbed,
        &[album.paranoid],
    )
    .await;
    let item_open = (
        read(storage.clone(), album.paranoid).await,
        read(storage.clone(), album.bonus).await,
    );
    grab_covering(&storage, album.id, "rid-album", GrabStatus::Grabbed, &[]).await;
    let album_open = read(storage.clone(), album.bonus).await;

    assert_eq!(
        (
            (false, false),
            ((false, true), (false, false)),
            (true, false)
        ),
        (before, item_open, album_open),
        "an item grab holds only its track, an album grab the album",
    );
}

#[tokio::test]
async fn a_track_s_judged_and_recently_failed_item_releases_are_its_own() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;
    let judged = failed_item_grab(
        &storage,
        album.id,
        "rid-judged",
        album.paranoid,
        "the download holds no copy of the wanted track",
        1_000,
    )
    .await;
    storage
        .grab_history()
        .stamp_matcher_version_of(judged.id, MATCHER)
        .await
        .expect("the verdict is stamped");
    failed_item_grab(
        &storage,
        album.id,
        "rid-recent",
        album.paranoid,
        "download stalled",
        5_000,
    )
    .await;
    failed_item_grab(
        &storage,
        album.id,
        "rid-other-track",
        album.bonus,
        "download stalled",
        5_000,
    )
    .await;
    let album_grab = grab_covering(&storage, album.id, "rid-album", GrabStatus::Failed, &[]).await;
    storage
        .grab_history()
        .stamp_matcher_version_of(album_grab.id, MATCHER)
        .await
        .expect("the album verdict is stamped");
    let history = storage.grab_history();

    assert_eq!(
        (vec!["rid-judged".to_owned()], vec!["rid-recent".to_owned()]),
        (
            history
                .judged_item_releases(album.paranoid, MATCHER)
                .await
                .expect("the judged item releases read"),
            history
                .failed_item_releases(album.paranoid, FOURTEEN_DAYS + 2_000)
                .await
                .expect("the failed item releases read"),
        ),
        "the track's judged release and its release failed in the last 14 days, never \
         another track's or the album's",
    );
}

#[tokio::test]
async fn an_item_copy_refused_twice_is_judged_for_its_track_and_never_blocklisted() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;
    let refusal = |refused_at| cider_storage::NewGrabRefusal {
        release_id: "rid-copy".to_owned(),
        title: "Various Artists - Late Night Tales".to_owned(),
        target: Some(album_target(album.id)),
        indexer: None,
        reason: "the peer no longer lists the file".to_owned(),
        refused_at,
    };
    let refusals = storage.grab_refusals();
    let item = [
        refusals
            .record_for_track(&refusal(1_000), album.paranoid)
            .await
            .expect("the first item refusal"),
        refusals
            .record_for_track(&refusal(1_100), album.paranoid)
            .await
            .expect("the second item refusal"),
    ];
    let album_refusal = refusals
        .record(&refusal(1_200))
        .await
        .expect("the album refusal");

    assert_eq!(
        (
            [cider_storage::Refusal::Recorded; 2],
            cider_storage::Refusal::Recorded,
            vec!["rid-copy".to_owned()],
            Vec::<String>::new(),
            0,
        ),
        (
            item,
            album_refusal,
            refusals
                .barred_for_track(album.paranoid, 2_000)
                .await
                .expect("the track's refusals read"),
            refusals
                .barred_for_track(album.bonus, 2_000)
                .await
                .expect("another track's refusals read"),
            storage
                .blocklist()
                .list()
                .await
                .expect("the blocklist reads")
                .len(),
        ),
        "two refusals for the track judge the copy for it alone, and neither blocklists it \
         nor counts toward the album's",
    );
}

#[tokio::test]
async fn a_rejected_copy_of_an_item_grab_is_barred_for_its_track_alone_and_for_good() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;
    let item = grab_covering(
        &storage,
        album.id,
        "rid-item",
        GrabStatus::Imported,
        &[album.paranoid],
    )
    .await;
    let whole = grab_covering(&storage, album.id, "rid-album", GrabStatus::Imported, &[]).await;
    let files = storage.track_files();
    for (grab, path) in [(&item, "/item.flac"), (&whole, "/album.flac")] {
        let file = files
            .insert(&NewTrackFile {
                grab_id: Some(grab.id),
                ..new_track_file(album.paranoid, path)
            })
            .await
            .expect("the landed file");
        let rejection = storage
            .blocklist()
            .rejection_of(grab, Some(album.paranoid), at(4_000))
            .await
            .expect("what the rejection bars");
        files
            .delete_recorded(
                file.id,
                &file.path,
                file.grab_id,
                &track_deleted(album.paranoid),
                Some(OnDelete::Reject(&rejection)),
            )
            .await
            .expect("the delete");
    }
    let a_month_later = 4_000 + 30 * 86_400;
    let refusals = storage.grab_refusals();
    refusals
        .record_for_track(
            &cider_storage::NewGrabRefusal {
                release_id: "rid-other".to_owned(),
                title: "Various Artists - Late Night Tales".to_owned(),
                target: Some(album_target(album.id)),
                indexer: None,
                reason: "the peer no longer lists the file".to_owned(),
                refused_at: a_month_later,
            },
            album.paranoid,
        )
        .await
        .expect("a later refusal, which forgets the old ones");

    assert_eq!(
        (
            vec!["rid-item".to_owned()],
            Vec::<String>::new(),
            vec!["rid-album".to_owned()],
        ),
        (
            refusals
                .barred_for_track(album.paranoid, a_month_later)
                .await
                .expect("the track's barred copies"),
            refusals
                .barred_for_track(album.bonus, a_month_later)
                .await
                .expect("another track's barred copies"),
            storage
                .blocklist()
                .list()
                .await
                .expect("the blocklist")
                .into_iter()
                .map(|entry| entry.release_id)
                .collect(),
        ),
        "the item grab's release stays barred for its one track; the album grab's is blocklisted",
    );
}

#[tokio::test]
async fn a_matcher_entry_bars_no_other_title() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;
    let blocklist = storage.blocklist();
    for (release, kind) in [
        ("rid-matcher", BlocklistKind::Matcher { version: MATCHER }),
        ("rid-temporary", BlocklistKind::Temporary),
    ] {
        let grab = grab_covering(&storage, album.id, release, GrabStatus::Failed, &[]).await;
        assert!(
            blocklist
                .insert_for_grab(&grab, "matched nothing", 1_000, kind)
                .await
                .expect("the entry writes"),
            "the entry is written",
        );
    }
    blocklist
        .insert(&NewBlocklistEntry {
            release_id: "rid-permanent".to_owned(),
            title: None,
            target: None,
            reason: "deleted by the operator".to_owned(),
            indexer: None,
            blocklisted_at: 1_000,
        })
        .await
        .expect("the permanent entry");

    let snapshot = blocklist.release_ids().await.expect("the blocklist read");
    let ids = ["rid-matcher", "rid-temporary", "rid-permanent"];

    assert_eq!(
        ([true, true, true], [false, true, true]),
        (
            ids.map(|id| snapshot.contains(id)),
            ids.map(|id| snapshot.bars_any_title(id)),
        ),
        "every entry is in the snapshot; a matcher entry bars no other title, temporary and \
         permanent ones do",
    );
}

#[tokio::test]
async fn item_fill_candidates_miss_a_wanted_file_and_hold_one_or_want_one_track() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;
    let artist = storage
        .albums()
        .by_id(album.id)
        .await
        .expect("the album reads")
        .expect("the album exists")
        .artist_id;
    let one_song = seed_album(&storage, artist, SECOND_ALBUM_MB, "Kid A").await;
    storage
        .tracks()
        .create(&new_track(one_song, None, 1, 1, "Idioteque"))
        .await
        .expect("the one-song album's track");
    let two_songs = seed_album(&storage, artist, ALBUM_MB_2, "Amnesiac").await;
    for (number, title) in [(1, "Pyramid Song"), (2, "Knives Out")] {
        storage
            .tracks()
            .create(&new_track(two_songs, None, 1, number, title))
            .await
            .expect("the two-song album's track");
    }
    let one_wanted = populated(&storage, artist, ALBUM_MB_3, "In Rainbows", "Nude").await;
    let held_optional = populated(&storage, artist, ALBUM_MB_4, "Pablo Honey", "Creep").await;
    let creep = storage
        .tracks()
        .by_album(held_optional)
        .await
        .expect("the tracks read")[0]
        .id;
    storage
        .track_files()
        .insert(&new_track_file(
            creep,
            "/data/music/Radiohead/01 Creep.flac",
        ))
        .await
        .expect("Creep's file");
    let albums = [album.id, one_song, two_songs, one_wanted, held_optional];

    let monitored = storage
        .albums()
        .item_fill_candidates()
        .await
        .expect("the candidates read");
    for id in albums {
        storage
            .albums()
            .set_monitored(id, false)
            .await
            .expect("the album is unmonitored");
    }

    assert_eq!(
        (vec![album.id, one_song, one_wanted], Vec::<i64>::new()),
        (
            monitored,
            storage
                .albums()
                .item_fill_candidates()
                .await
                .expect("the candidates read again"),
        ),
        "a monitored album missing a wanted track's file that holds a file or wants that \
         track alone, never one wanting two tracks with no file, nor one missing only an \
         optional track",
    );
}

// An album of `wanted` and an optional Bonus, neither holding a file.
async fn populated(storage: &Storage, artist_id: i64, mb: &str, title: &str, wanted: &str) -> i64 {
    let id = seed_album(storage, artist_id, mb, title).await;
    storage
        .tracks()
        .populate_edition(
            id,
            &AlbumEdition::Standard,
            &[edition_at(1, wanted, false), edition_at(2, "Bonus", true)],
            at(1_000),
        )
        .await
        .expect("the album is populated");
    id
}

#[tokio::test]
async fn a_track_s_own_search_stamp_reads_back() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let album = listed_album(&storage).await;
    let tracks = storage.tracks();
    tracks
        .mark_searched(album.paranoid, at(7_000))
        .await
        .expect("the track is stamped");

    assert_eq!(
        HashMap::from([(album.paranoid, at(7_000))]),
        tracks
            .last_searched(album.id)
            .await
            .expect("the stamps read"),
        "only the stamped track has a stamp",
    );
}
