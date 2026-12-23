#![allow(clippy::expect_used, clippy::panic)]
use std::collections::{HashMap, HashSet};

use super::{
    AlbumNotes, AlbumView, ArtistDetailView, ArtistView, MetadataProfileView, MissingAlbumView,
    TrackFileView,
};
use crate::library_state::LibraryStateView;
use crate::music_routes::port::ArtistDetail;
use cider_core::{
    Album, Artist, MbId, MetadataProfile, MetadataProfileKind, QualityTier, ReleaseType, Track,
    TrackFile,
};
use cider_storage::test_util::at;
use cider_storage::{AlbumCounts, AlbumTrackFacets};

#[test]
fn artist_view_projects_newtypes_to_scalars() {
    let artist = Artist {
        id: 7,
        mb_id: Some(MbId::try_from("83d91898-7763-47d7-b03b-b92132375c47").expect("mbid")),
        name: "Pink Floyd".to_owned(),
        sort_name: "Pink Floyd".to_owned(),
        country: Some("GB".to_owned()),
        genres: vec!["progressive rock".to_owned()],
        monitored: true,
        metadata_profile_id: 1,
        quality_profile_id: 2,
        root_folder_id: 3,
        path: None,
        added_at: at(1_000),
        last_search_at: None,
        image_url: None,
        bio: None,
        bio_source_url: None,
    };
    let view = ArtistView::from(artist);
    assert_eq!(
        Some("83d91898-7763-47d7-b03b-b92132375c47".to_owned()),
        view.mb_id,
    );
    assert_eq!("1970-01-01T00:16:40+00:00", view.added_at);
    assert_eq!(0, view.album_count, "From defaults album counts to zero");
    assert_eq!(0, view.monitored_album_count);
}

#[test]
fn artist_view_with_counts_carries_the_album_counts() {
    let artist = Artist {
        id: 7,
        mb_id: None,
        name: "Pink Floyd".to_owned(),
        sort_name: "Pink Floyd".to_owned(),
        country: Some("GB".to_owned()),
        genres: vec!["progressive rock".to_owned()],
        monitored: true,
        metadata_profile_id: 1,
        quality_profile_id: 2,
        root_folder_id: 3,
        path: None,
        added_at: at(1_000),
        last_search_at: None,
        image_url: None,
        bio: None,
        bio_source_url: None,
    };
    let counts = AlbumCounts {
        total: 5,
        monitored: 3,
        held: 2,
        complete: 1,
    };
    let view = ArtistView::with_counts(artist, counts, Vec::new(), LibraryStateView::Missing);
    assert_eq!(
        counts,
        AlbumCounts {
            total: view.album_count,
            monitored: view.monitored_album_count,
            held: view.held_album_count,
            complete: view.complete_album_count,
        },
    );
    assert_eq!(LibraryStateView::Missing, view.state);
}

#[test]
fn album_view_projects_release_type_to_its_storage_string() {
    let album = Album {
        id: 9,
        artist_id: 7,
        mb_id: None,
        title: "Animals".to_owned(),
        release_type: ReleaseType::Album,
        released_at: None,
        monitored: false,
        cover_art_url: None,
    };
    let view = AlbumView::from(album);
    assert_eq!("Album", view.release_type);
    assert!(!view.monitored);
    assert_eq!(0, view.track_count, "From defaults track facets to zero");
    assert_eq!(0, view.have_track_count);
    assert_eq!(
        (false, None),
        (view.best_quality_reached, view.edition_judged_at),
        "From carries no notes",
    );
}

fn album(id: i64, title: &str) -> Album {
    Album {
        id,
        artist_id: 7,
        mb_id: None,
        title: title.to_owned(),
        release_type: ReleaseType::Album,
        released_at: None,
        monitored: true,
        cover_art_url: None,
    }
}

#[test]
fn album_view_with_facets_carries_the_track_counts() {
    let view = AlbumView::with_facets(
        album(9, "Animals"),
        10,
        4,
        LibraryStateView::Missing,
        &AlbumNotes::default(),
    );
    assert_eq!(10, view.track_count);
    assert_eq!(4, view.have_track_count);
    assert_eq!(LibraryStateView::Missing, view.state);
}

#[test]
fn album_view_with_facets_carries_only_its_own_notes() {
    let notes = AlbumNotes {
        best_quality_reached: HashSet::from([9, 10]),
        edition_judged_at: HashMap::from([(9, at(1_000))]),
    };

    let views = [9, 11].map(|id| {
        let view = AlbumView::with_facets(
            album(id, "Animals"),
            1,
            1,
            LibraryStateView::Available,
            &notes,
        );
        (view.best_quality_reached, view.edition_judged_at)
    });

    assert_eq!(
        [
            (true, Some("1970-01-01T00:16:40+00:00".to_owned())),
            (false, None),
        ],
        views,
        "an album reads its own entries as RFC3339 and an album without any reads null",
    );
}

#[test]
fn album_view_surfaces_the_derived_cover_art_url() {
    let url = cider_core::release_group_cover_art_url(
        &MbId::try_from("f22942a1-6f70-4f48-866e-238cb2308fbd").expect("mbid"),
    );
    let album = Album {
        cover_art_url: Some(url.clone()),
        ..album(9, "Animals")
    };
    let view = AlbumView::from(album);
    assert_eq!(Some(url), view.cover_art_url);
}

#[test]
fn artist_detail_view_derives_track_total_and_complete_albums() {
    let artist = Artist {
        id: 7,
        mb_id: None,
        name: "Pink Floyd".to_owned(),
        sort_name: "Pink Floyd".to_owned(),
        country: Some("GB".to_owned()),
        genres: vec!["progressive rock".to_owned()],
        monitored: true,
        metadata_profile_id: 1,
        quality_profile_id: 2,
        root_folder_id: 3,
        path: None,
        added_at: at(1_000),
        last_search_at: None,
        image_url: None,
        bio: None,
        bio_source_url: None,
    };
    // Album 9 is complete (5/5), album 10 is partial (2/4), album 11 has no
    // facet entry (a track-less album) and must not count as complete.
    let album_facets = HashMap::from([
        (
            9,
            AlbumTrackFacets {
                total: 5,
                have: 5,
                missing: 0,
            },
        ),
        (
            10,
            AlbumTrackFacets {
                total: 4,
                have: 2,
                missing: 2,
            },
        ),
    ]);
    let detail = ArtistDetail {
        artist,
        albums: vec![
            album(9, "Animals"),
            album(10, "The Wall"),
            album(11, "Demos"),
        ],
        history: vec![],
        album_facets,
        studio_albums_lacking: 0,
    };
    let view = ArtistDetailView::assemble(
        detail,
        &HashSet::new(),
        &AlbumNotes::default(),
        Vec::new(),
        at(2_000),
    );
    assert_eq!(
        vec![MissingAlbumView {
            id: 10,
            title: "The Wall".to_owned(),
            missing_tracks: 2,
        }],
        view.artist.missing_albums,
    );
    assert_eq!(Some("GB".to_owned()), view.country);
    assert_eq!(vec!["progressive rock".to_owned()], view.genres);
    assert_eq!(9, view.track_total, "5 + 4 + 0");
    assert_eq!(1, view.complete_album_count, "only album 9 is complete");
    assert_eq!(5, view.albums[0].track_count);
    assert_eq!(5, view.albums[0].have_track_count);
    assert_eq!(
        0, view.albums[2].track_count,
        "track-less album defaults to 0"
    );
}

#[test]
fn track_file_view_projects_track_fields_and_quality() {
    let track = Track {
        id: 3,
        album_id: 9,
        mb_id: None,
        disc_number: 1,
        track_number: 4,
        title: "Pigs on the Wing".to_owned(),
        duration_ms: Some(85_000),
    };
    let file = TrackFile {
        id: 42,
        track_id: 3,
        path: "/data/music/animals/04.flac".to_owned(),
        size_bytes: 27_000_000,
        quality: Some(QualityTier::Flac),
        parsed: None,
        imported_at: at(1_000),
        grab_id: None,
    };
    let view = TrackFileView::new(file, &track, false);
    assert_eq!(42, view.id);
    assert_eq!(3, view.track_id);
    assert_eq!(4, view.track_number);
    assert_eq!("Pigs on the Wing", view.track_title);
    assert_eq!("/data/music/animals/04.flac", view.path);
    assert_eq!(27_000_000, view.size_bytes);
    assert_eq!(Some("Flac".to_owned()), view.quality);
    assert_eq!("1970-01-01T00:16:40+00:00", view.imported_at);
}

#[test]
fn track_file_view_leaves_unclassified_quality_none() {
    let track = Track {
        id: 1,
        album_id: 1,
        mb_id: None,
        disc_number: 1,
        track_number: 1,
        title: "Untagged".to_owned(),
        duration_ms: None,
    };
    let file = TrackFile {
        id: 1,
        track_id: 1,
        path: "/data/music/x/01.mp3".to_owned(),
        size_bytes: 1,
        quality: None,
        parsed: None,
        imported_at: at(0),
        grab_id: None,
    };
    assert_eq!(None, TrackFileView::new(file, &track, false).quality);
}

#[test]
fn metadata_profile_view_flags_seeded_ids() {
    let seeded = MetadataProfile {
        id: 1,
        name: "Standard".to_owned(),
        kind: MetadataProfileKind::Standard,
        allowed_release_types: vec![ReleaseType::Album, ReleaseType::Ep],
        is_default: false,
        created_at: at(0),
    };
    let view = MetadataProfileView::from(seeded);
    assert!(view.seeded, "id 1 is a seeded profile");
    assert_eq!(
        vec!["Album".to_owned(), "Ep".to_owned()],
        view.allowed_release_types
    );

    let custom = MetadataProfile {
        id: 99,
        name: "Custom".to_owned(),
        kind: MetadataProfileKind::Standard,
        allowed_release_types: vec![],
        is_default: false,
        created_at: at(0),
    };
    assert!(!MetadataProfileView::from(custom).seeded, "id 99 is custom");
}
