use cider_core::{
    Album, AlbumEdition, Artist, EditionExtra, GrabStatus, GrabTargetKind, MbId, MediaType,
    MetadataProfile, QualityTier, ReleaseType, Track, TrackHistoryKind,
};
use cider_storage::repo::{
    DayOffset, EditionRewrite, EditionTrack, KeptTrack, NewAlbum, NewArtist, NewTrack,
    NewTrackFile, NewTrackHistory,
};
use cider_storage::test_util::{self, Placement, at};
use cider_storage::{GrabRecord, GrabTarget, MatcherVersion, NewGrab, Storage};
use jiff::tz::Offset;

pub const ARTIST_MB: &str = "b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d";
pub const ALBUM_MB: &str = "f22942a1-6f70-4f48-866e-238cb2308fbd";
pub const TRACK_MB: &str = "c5e2f0e7-7e2a-4b1e-9f1a-2c3d4e5f6a7b";
// A further MusicBrainz recording id for the track-refill repo tests.
pub const RECORDING_2: &str = "c5e2f0e7-7e2a-4b1e-9f1a-000000000002";
// Two more release-group ids for the title-delete tests' extra albums.
pub const SECOND_ALBUM_MB: &str = "1dc4c347-a1db-32aa-b14f-bc9cc507b843";
pub const SECOND_ARTIST_MB: &str = "6e3c1a6d-6b9f-4a59-9b0a-3f0c2f1d4e02";
pub const THIRD_ALBUM_MB: &str = "b1392450-e666-3926-a536-22c65f834433";
pub const ALBUM_MB_2: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
pub const ALBUM_MB_3: &str = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
pub const RECORDING_A: &str = "c5e2f0e7-7e2a-4b1e-9f1a-00000000000a";
pub const RECORDING_B: &str = "c5e2f0e7-7e2a-4b1e-9f1a-00000000000b";
pub const ALBUM_MB_4: &str = "cccccccc-cccc-4ccc-8ccc-cccccccccccc";
pub const DAY: i64 = 86_400;
pub const UTC_DAYS: DayOffset = DayOffset::of(Offset::UTC);
pub const MATCHER: MatcherVersion = MatcherVersion::new(6);
pub const REWRITE_RELEASE: &str = "24036e7c-ef22-40db-a688-d30f2b9f4b44";

pub struct TwoAlbums {
    // `OK Computer`.
    pub first: i64,
    // `Airbag EP`.
    pub second: i64,
}

pub struct Artists {
    pub merging: i64,
    pub other: i64,
}

pub struct Listing {
    pub album: i64,
    pub tracks: Vec<i64>,
}

// An album holding four tracks — `1-1` filed, `1-2`, `1-3` and `1-4` file-less — whose `1-3` and `1-4` the track refresh found off the standard edition.
pub struct EditionAlbum {
    pub album_id: i64,
    pub filed: i64,
    pub wanted: i64,
    pub extra: i64,
    pub rewanted: i64,
}

// An album populated with Airbag (1-1), Paranoid Android (1-2) and an optional
// Bonus (1-3) the operator wanted; Airbag holds a file and an import row.
pub struct ListedAlbum {
    pub id: i64,
    pub airbag: i64,
    pub paranoid: i64,
    pub bonus: i64,
}

pub fn mbid(s: &str) -> MbId {
    MbId::try_from(s).expect("valid mbid")
}

// Metadata profiles are seeded by the migration, so the metadata-profile id is looked up there.
pub async fn artist_fixtures(storage: &Storage) -> (i64, i64, i64) {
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

pub fn new_artist(mb: &str, name: &str, root: i64, quality: i64, metadata: i64) -> NewArtist {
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

pub async fn seed_artist(storage: &Storage, mb: &str, name: &str) -> i64 {
    let (root, quality, metadata) = artist_fixtures(storage).await;
    storage
        .artists()
        .create(&new_artist(mb, name, root, quality, metadata))
        .await
        .expect("create artist")
        .id
}

pub fn new_album(artist_id: i64, mb: &str, title: &str) -> NewAlbum {
    NewAlbum {
        artist_id,
        mb_id: Some(mbid(mb)),
        title: title.to_owned(),
        release_type: ReleaseType::Album,
        released_at: Some(at(1_000)),
        monitored: true,
    }
}

pub async fn seed_album(storage: &Storage, artist_id: i64, mb: &str, title: &str) -> i64 {
    storage
        .albums()
        .create(&new_album(artist_id, mb, title))
        .await
        .expect("create album")
        .id
}

pub fn new_track(album_id: i64, mb: Option<&str>, disc: u16, number: u16, title: &str) -> NewTrack {
    NewTrack {
        album_id,
        mb_id: mb.map(mbid),
        disc_number: disc,
        track_number: number,
        title: title.to_owned(),
        duration_ms: Some(261_000),
    }
}

pub const fn album_target(id: i64) -> GrabTarget {
    GrabTarget {
        kind: GrabTargetKind::Album,
        id,
    }
}

pub async fn add_artist(storage: &Storage, fixtures: (i64, i64, i64), mb: &str, name: &str) -> i64 {
    let (root, quality, metadata) = fixtures;
    storage
        .artists()
        .create(&new_artist(mb, name, root, quality, metadata))
        .await
        .expect("create artist")
        .id
}

pub fn monitored_album(artist_id: i64, title: &str, monitored: bool) -> NewAlbum {
    NewAlbum {
        artist_id,
        mb_id: None,
        title: title.to_owned(),
        release_type: ReleaseType::Album,
        released_at: None,
        monitored,
    }
}

pub fn new_track_file_at(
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

pub async fn seed_album_for_tracks(storage: &Storage) -> i64 {
    let artist_id = seed_artist(storage, ARTIST_MB, "Radiohead").await;
    seed_album(storage, artist_id, ALBUM_MB, "OK Computer").await
}

pub async fn seed_two_albums(storage: &Storage) -> TwoAlbums {
    let artist_id = seed_artist(storage, ARTIST_MB, "Radiohead").await;
    TwoAlbums {
        first: seed_album(storage, artist_id, ALBUM_MB, "OK Computer").await,
        second: seed_album(storage, artist_id, ALBUM_MB_2, "Airbag EP").await,
    }
}

pub async fn store_file(storage: &Storage, track_id: i64, path: &str) -> i64 {
    storage
        .track_files()
        .insert(&new_track_file(track_id, path))
        .await
        .expect("seed file")
        .id
}

pub async fn refresh_candidate_ids(storage: &Storage, artist_id: i64) -> Vec<i64> {
    storage
        .albums()
        .track_refresh_candidates(artist_id)
        .await
        .expect("refresh candidates")
        .into_iter()
        .map(|album| album.id)
        .collect()
}

pub async fn link_to_a_landed_grab(storage: &Storage, file_id: i64) -> i64 {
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

pub async fn seed_track(storage: &Storage) -> i64 {
    let album_id = seed_album_for_tracks(storage).await;
    storage
        .tracks()
        .create(&new_track(album_id, Some(TRACK_MB), 1, 5, "Karma Police"))
        .await
        .expect("create track")
        .id
}

pub fn new_track_file(track_id: i64, path: &str) -> NewTrackFile {
    new_track_file_at(track_id, path, Some(QualityTier::Flac), 41_000_000, 3_000)
}

pub async fn two_artists(storage: &Storage) -> Artists {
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

pub async fn album_listing(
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

pub fn track_deleted(track_id: i64) -> NewTrackHistory {
    NewTrackHistory {
        track_id,
        kind: TrackHistoryKind::Deleted,
        release_title: None,
        created_at: at(4_000),
    }
}

pub async fn album_with_tracks(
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

pub async fn seed_edition_album(storage: &Storage) -> EditionAlbum {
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

pub async fn judged_grab(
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

pub const fn matcher_entry() -> cider_storage::BlocklistKind {
    cider_storage::BlocklistKind::Matcher { version: MATCHER }
}

pub fn edition_at(number: u16, title: &str, optional: bool) -> EditionTrack {
    EditionTrack {
        mb_id: None,
        disc_number: 1,
        track_number: number,
        title: title.to_owned(),
        duration_ms: None,
        optional,
    }
}

pub async fn listed_album(storage: &Storage) -> ListedAlbum {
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
pub fn swap_rewrite(album: &ListedAlbum) -> EditionRewrite {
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
