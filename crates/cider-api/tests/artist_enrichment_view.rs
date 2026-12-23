#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::collections::HashMap;

use cider_api::music_routes::port::ArtistDetail;
use cider_api::music_routes::view::{AlbumNotes, ArtistDetailView};
use cider_core::{Artist, MbId};
use cider_storage::test_util::at;

fn enriched_artist() -> Artist {
    Artist {
        id: 1,
        mb_id: Some(MbId::try_from("a74b1b7f-71a5-4011-9441-d0b5e4122711").expect("mbid")),
        name: "Radiohead".to_owned(),
        sort_name: "Radiohead".to_owned(),
        country: Some("GB".to_owned()),
        genres: vec!["Alternative".to_owned()],
        monitored: true,
        metadata_profile_id: 1,
        quality_profile_id: 1,
        root_folder_id: 1,
        path: None,
        added_at: at(2_000),
        last_search_at: None,
        image_url: Some(
            "https://commons.wikimedia.org/wiki/Special:FilePath/logo.png?width=640".to_owned(),
        ),
        bio: Some("An English rock band from Abingdon.".to_owned()),
        bio_source_url: Some("https://en.wikipedia.org/wiki/Radiohead".to_owned()),
    }
}

fn detail(artist: Artist) -> ArtistDetail {
    ArtistDetail {
        artist,
        albums: Vec::new(),
        history: Vec::new(),
        album_facets: HashMap::new(),
        studio_albums_lacking: 0,
    }
}

#[test]
fn detail_view_exposes_the_enrichment_fields_top_level() {
    let view = ArtistDetailView::assemble(
        detail(enriched_artist()),
        &std::collections::HashSet::new(),
        &AlbumNotes::default(),
        Vec::new(),
        at(2_000),
    );
    let json = serde_json::to_value(&view).expect("serialise view");

    assert_eq!(
        Some("https://commons.wikimedia.org/wiki/Special:FilePath/logo.png?width=640"),
        json["image_url"].as_str(),
        "image_url is a top-level wire field",
    );
    assert_eq!(
        Some("An English rock band from Abingdon."),
        json["bio"].as_str(),
        "bio is a top-level wire field",
    );
    assert_eq!(
        Some("https://en.wikipedia.org/wiki/Radiohead"),
        json["bio_source_url"].as_str(),
        "bio_source_url is a top-level wire field",
    );
}

#[test]
fn detail_view_carries_absent_enrichment_as_null() {
    let mut artist = enriched_artist();
    artist.image_url = None;
    artist.bio = None;
    artist.bio_source_url = None;

    let view = ArtistDetailView::assemble(
        detail(artist),
        &std::collections::HashSet::new(),
        &AlbumNotes::default(),
        Vec::new(),
        at(2_000),
    );
    let json = serde_json::to_value(&view).expect("serialise view");

    assert!(
        json["image_url"].is_null(),
        "absent image serialises as null"
    );
    assert!(json["bio"].is_null(), "absent bio serialises as null");
    assert!(
        json["bio_source_url"].is_null(),
        "absent bio_source_url serialises as null",
    );
}
