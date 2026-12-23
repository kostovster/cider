#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use jiff::Timestamp;

use crate::{
    Album, Artist, EditionExtra, MbId, ReleaseType, TrackHistoryKind, VARIOUS_ARTISTS_MBID,
};

fn at(secs: i64) -> Timestamp {
    Timestamp::from_second(secs).expect("fixed timestamp is valid")
}

fn named_various_artists(mb_id: Option<&str>) -> Artist {
    Artist {
        id: 1,
        mb_id: mb_id.map(|id| MbId::try_from(id).expect("a canonical mbid")),
        name: "Various Artists".to_owned(),
        sort_name: "Various Artists".to_owned(),
        country: None,
        genres: Vec::new(),
        monitored: true,
        metadata_profile_id: 1,
        quality_profile_id: 1,
        root_folder_id: 1,
        path: None,
        added_at: at(1),
        last_search_at: None,
        image_url: None,
        bio: None,
        bio_source_url: None,
    }
}

#[test]
fn various_artists_is_known_by_its_musicbrainz_id() {
    assert_eq!(
        [true, false, false],
        [
            named_various_artists(Some(VARIOUS_ARTISTS_MBID)).is_various_artists(),
            named_various_artists(Some("11111111-1111-4111-8111-111111111111"))
                .is_various_artists(),
            named_various_artists(None).is_various_artists(),
        ],
        "the special mbid marks a compilation; an artist named Various Artists with \
             another mbid or none is not one",
    );
}

#[test]
fn an_album_is_missing_from_the_later_of_its_release_and_its_artists_add() {
    let album = |released_at: Option<i64>| Album {
        id: 1,
        artist_id: 1,
        mb_id: None,
        title: "Animals".to_owned(),
        release_type: ReleaseType::Album,
        released_at: released_at.map(at),
        monitored: true,
        cover_art_url: None,
    };
    assert_eq!(
        [at(500), at(900), at(900)],
        [
            album(Some(500)).missing_since(at(100)),
            album(Some(500)).missing_since(at(900)),
            album(None).missing_since(at(900)),
        ],
    );
}

#[test]
fn an_album_is_out_once_monitored_and_released() {
    let album = |released_at: Option<i64>, monitored: bool| Album {
        id: 1,
        artist_id: 1,
        mb_id: None,
        title: "Animals".to_owned(),
        release_type: ReleaseType::Album,
        released_at: released_at.map(at),
        monitored,
        cover_art_url: None,
    };
    assert_eq!(
        [true, false, false, true],
        [
            album(Some(500), true).is_out(at(500)),
            album(Some(501), true).is_out(at(500)),
            album(Some(500), false).is_out(at(500)),
            album(None, true).is_out(at(500)),
        ],
        "out on its release second, not a second before it, never unmonitored, and \
             always with no release date",
    );
}

#[test]
fn edition_extra_round_trips_through_its_storage_string() {
    assert_eq!(
        (
            vec![Some(EditionExtra::Optional), Some(EditionExtra::Wanted)],
            None,
        ),
        (
            [EditionExtra::Optional, EditionExtra::Wanted]
                .into_iter()
                .map(|extra| EditionExtra::parse(extra.as_str()))
                .collect::<Vec<_>>(),
            EditionExtra::parse("Optional"),
        ),
        "each standing parses back from its own string, and the parse is exact",
    );
}

#[test]
fn history_kind_round_trips_through_storage_string() {
    for kind in TrackHistoryKind::ALL {
        assert_eq!(Some(kind), TrackHistoryKind::parse(kind.as_str()));
    }
}

#[test]
fn unknown_history_kind_string_does_not_parse() {
    assert_eq!(None, TrackHistoryKind::parse("renamed"));
    assert_eq!(None, TrackHistoryKind::parse(""));
}

#[test]
fn history_kind_display_matches_storage_string() {
    // Mirrors the movie/episode history kinds: grabbed/imported/upgraded/
    // failed/deleted, lowercase storage-contract strings.
    assert_eq!("grabbed", TrackHistoryKind::Grabbed.to_string());
    assert_eq!("imported", TrackHistoryKind::Imported.to_string());
    assert_eq!("upgraded", TrackHistoryKind::Upgraded.to_string());
    assert_eq!("failed", TrackHistoryKind::Failed.to_string());
    assert_eq!("deleted", TrackHistoryKind::Deleted.to_string());
}

#[test]
fn release_type_all_lists_every_variant() {
    // ALL must enumerate the seven release types exactly once.
    assert_eq!(7, ReleaseType::ALL.len());
    assert!(ReleaseType::ALL.contains(&ReleaseType::Album));
    assert!(ReleaseType::ALL.contains(&ReleaseType::Ep));
    assert!(ReleaseType::ALL.contains(&ReleaseType::Single));
    assert!(ReleaseType::ALL.contains(&ReleaseType::Compilation));
    assert!(ReleaseType::ALL.contains(&ReleaseType::Live));
    assert!(ReleaseType::ALL.contains(&ReleaseType::Soundtrack));
    assert!(ReleaseType::ALL.contains(&ReleaseType::Other));
}

#[test]
fn every_release_type_parses_back_from_its_storage_string() {
    assert_eq!(
        ReleaseType::ALL.map(Some),
        ReleaseType::ALL.map(|release_type| ReleaseType::parse(release_type.as_str())),
        "each release type parses back from the string it stores",
    );
}

#[test]
fn a_string_naming_no_release_type_parses_to_none() {
    assert_eq!(
        [None, None, None],
        ["album", "EP", ""].map(ReleaseType::parse),
        "only a release type's exact storage string parses",
    );
}

#[cfg(feature = "serde")]
#[test]
fn release_type_serializes_to_its_exact_storage_discriminant() {
    // The `albums.release_type` column and the metadata-profile
    // `allowed_release_types` JSON store these exact bare-name strings.
    // Frozen storage contract.
    for (variant, json) in [
        (ReleaseType::Album, "\"Album\""),
        (ReleaseType::Ep, "\"Ep\""),
        (ReleaseType::Single, "\"Single\""),
        (ReleaseType::Compilation, "\"Compilation\""),
        (ReleaseType::Live, "\"Live\""),
        (ReleaseType::Soundtrack, "\"Soundtrack\""),
        (ReleaseType::Other, "\"Other\""),
    ] {
        assert_eq!(
            json,
            serde_json::to_string(&variant).expect("serialize release type"),
            "the {variant:?} storage discriminant is frozen",
        );
        let back: ReleaseType = serde_json::from_str(json).expect("deserialize release type");
        assert_eq!(variant, back);
    }
}

#[test]
fn cover_art_url_is_the_front_500_release_group_variant() {
    use crate::{MbId, release_group_cover_art_url};
    let mb_id = MbId::try_from("f22942a1-6f70-4f48-866e-238cb2308fbd").expect("mbid");
    assert_eq!(
        release_group_cover_art_url(&mb_id),
        "https://coverartarchive.org/release-group/\
             f22942a1-6f70-4f48-866e-238cb2308fbd/front-500"
    );
}

#[cfg(feature = "serde")]
#[test]
fn artist_serde_round_trips() {
    use crate::{Artist, MbId};
    let artist = Artist {
        id: 1,
        mb_id: Some(MbId::try_from("b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d").expect("mbid")),
        name: "Radiohead".to_owned(),
        sort_name: "Radiohead".to_owned(),
        country: Some("GB".to_owned()),
        genres: vec!["Alternative".to_owned(), "Art rock".to_owned()],
        monitored: true,
        metadata_profile_id: 1,
        quality_profile_id: 1,
        root_folder_id: 1,
        path: Some("/data/music/Radiohead".to_owned()),
        added_at: Timestamp::from_second(2_000).expect("ts"),
        last_search_at: None,
        image_url: None,
        bio: None,
        bio_source_url: None,
    };
    let json = serde_json::to_string(&artist).expect("serialize artist");
    let back: Artist = serde_json::from_str(&json).expect("deserialize artist");
    assert_eq!(artist, back);
}

#[cfg(feature = "serde")]
#[test]
fn album_carries_release_type_and_round_trips() {
    use crate::{Album, MbId, ReleaseType};
    let album = Album {
        id: 1,
        artist_id: 1,
        mb_id: Some(MbId::try_from("f22942a1-6f70-4f48-866e-238cb2308fbd").expect("mbid")),
        title: "OK Computer".to_owned(),
        release_type: ReleaseType::Album,
        released_at: Some(Timestamp::from_second(1_000).expect("ts")),
        monitored: true,
        cover_art_url: None,
    };
    let json = serde_json::to_string(&album).expect("serialize album");
    let back: Album = serde_json::from_str(&json).expect("deserialize album");
    assert_eq!(album, back);
}

#[cfg(feature = "serde")]
#[test]
fn track_round_trips_with_optional_duration() {
    use crate::Track;
    let track = Track {
        id: 1,
        album_id: 1,
        mb_id: None,
        disc_number: 1,
        track_number: 5,
        title: "Karma Police".to_owned(),
        duration_ms: Some(261_000),
    };
    let json = serde_json::to_string(&track).expect("serialize track");
    let back: Track = serde_json::from_str(&json).expect("deserialize track");
    assert_eq!(track, back);
}

#[cfg(feature = "serde")]
#[test]
fn track_file_round_trips() {
    use crate::{QualityTier, TrackFile};
    let file = TrackFile {
        id: 1,
        track_id: 1,
        path: "/data/music/Radiohead/OK Computer/05 Karma Police.flac".to_owned(),
        size_bytes: 41_000_000,
        quality: Some(QualityTier::Flac),
        parsed: None,
        imported_at: Timestamp::from_second(3_000).expect("ts"),
        grab_id: Some(7),
    };
    let json = serde_json::to_string(&file).expect("serialize track file");
    let back: TrackFile = serde_json::from_str(&json).expect("deserialize track file");
    assert_eq!(file, back);
}

#[cfg(feature = "serde")]
#[test]
fn track_history_round_trips() {
    use crate::{TrackHistory, TrackHistoryKind};
    let history = TrackHistory {
        id: 1,
        track_id: 1,
        kind: TrackHistoryKind::Imported,
        release_title: Some("OK Computer (1997) [FLAC]".to_owned()),
        created_at: Timestamp::from_second(4_000).expect("ts"),
    };
    let json = serde_json::to_string(&history).expect("serialize track history");
    let back: TrackHistory = serde_json::from_str(&json).expect("deserialize track history");
    assert_eq!(history, back);
}
