use std::collections::BTreeSet;

use jiff::Timestamp;

use cider_api::music_routes::port::{AlbumAddition, ArtistLibrary as _, ArtistPatch};
use cider_core::{MbId, ReleaseType};
use cider_import::ImportError;
use cider_storage::Storage;
use cider_storage::test_util::at;

use super::{
    ARTIST_MBID, add_request, adding, album_meta, default_profile, fake_provider, held_album,
    monitored_release_types, seeded_storage, the_providers_artist,
};
use crate::music::{AlbumAdd, MusicCollaborators};

async fn stored_artist(storage: &Storage, root_id: i64, quality_id: i64, profile: i64) -> i64 {
    let (collaborators, mut request) = add_request(storage, root_id, quality_id, profile);
    request.monitored = false;
    collaborators
        .add(&request, Timestamp::now())
        .await
        .expect("add")
        .id
}

fn patching(storage: &Storage) -> MusicCollaborators {
    add_request(storage, 0, 0, 0).0
}

#[tokio::test]
async fn a_patch_naming_a_profile_and_monitored_applies_the_profile_first() {
    let (storage, root_id, quality_id, _dir) = seeded_storage().await;
    let artist_id = stored_artist(&storage, root_id, quality_id, 2).await;
    let default = default_profile(&storage).await;

    let patched = patching(&storage)
        .update(
            artist_id,
            &ArtistPatch {
                monitored: Some(true),
                metadata_profile_id: Some(default),
                ..ArtistPatch::default()
            },
        )
        .await
        .expect("patch")
        .expect("the artist");

    assert_eq!(
        (default, true, BTreeSet::from([ReleaseType::Album])),
        (
            patched.metadata_profile_id,
            patched.monitored,
            monitored_release_types(&storage, artist_id).await
        ),
        "the artist on None moves to Albums only, then monitors its album alone",
    );
    storage.close().await;
}

#[tokio::test]
async fn monitoring_an_artist_its_profile_allows_nothing_of_is_refused_by_name() {
    let (storage, root_id, quality_id, _dir) = seeded_storage().await;
    let artist_id = stored_artist(&storage, root_id, quality_id, 2).await;

    let err = patching(&storage)
        .update(
            artist_id,
            &ArtistPatch {
                monitored: Some(true),
                ..ArtistPatch::default()
            },
        )
        .await
        .expect_err("monitoring an artist on None is refused");

    assert_eq!(
        (
            "the metadata profile \"None\" allows none of the albums this artist's \
                 discography lists, so none was monitored; give the artist a profile that \
                 allows them, or monitor an album on its own"
                .to_owned(),
            BTreeSet::new(),
        ),
        (
            err.to_string(),
            monitored_release_types(&storage, artist_id).await
        ),
        "the refusal names the profile and nothing is monitored",
    );
    storage.close().await;
}

#[tokio::test]
async fn album_ops_reject_a_wrong_artist_path() {
    // An album addressed under the wrong artist id is a clean not-found for
    // the monitor toggle (None) and a not-found error for the search — never a
    // cross-artist mutation.
    use cider_api::music_routes::port::ArtistLibrary;
    let (storage, root_id, quality_id, _dir) = seeded_storage().await;
    let (collaborators, request) = add_request(&storage, root_id, quality_id, 1);
    let artist = collaborators
        .add(&request, Timestamp::now())
        .await
        .expect("add");
    let albums = storage.albums().by_artist(artist.id).await.expect("albums");
    let album_id = albums.first().expect("at least one album").id;
    let wrong_artist_id = artist.id + 999;

    // Monitor toggle under the wrong artist → None (handler maps to 404).
    let toggled = collaborators
        .set_album_monitored(wrong_artist_id, album_id, false)
        .await
        .expect("toggle ok");
    assert!(
        toggled.is_none(),
        "an album under the wrong artist must not be toggled",
    );
    let err = collaborators
        .search_album(wrong_artist_id, album_id)
        .await
        .expect_err("wrong-artist search is rejected");
    assert!(matches!(err, ImportError::AlbumNotFound { .. }));
    storage.close().await;
}

#[tokio::test]
async fn set_track_wanted_changes_only_a_marked_track_of_the_addressed_album() {
    use cider_api::music_routes::port::{ArtistLibrary, TrackWantOutcome};
    let (storage, root_id, quality_id, _dir) = seeded_storage().await;
    let (collaborators, request) = add_request(&storage, root_id, quality_id, 1);
    let artist = collaborators
        .add(&request, Timestamp::now())
        .await
        .expect("add");
    let album_id = storage.albums().by_artist(artist.id).await.expect("albums")[0].id;
    let mut track_ids = Vec::new();
    for (number, title) in [(1, "Standard"), (2, "Bonus")] {
        track_ids.push(
            storage
                .tracks()
                .create(&cider_storage::NewTrack {
                    album_id,
                    mb_id: None,
                    disc_number: 1,
                    track_number: number,
                    title: title.to_owned(),
                    duration_ms: None,
                })
                .await
                .expect("track")
                .id,
        );
    }
    storage
        .tracks()
        .mark_edition_extras(album_id, &[track_ids[1]], Timestamp::now())
        .await
        .expect("mark the bonus optional");

    let outcomes = [
        collaborators
            .set_track_wanted(artist.id + 999, album_id, track_ids[1], true)
            .await
            .expect("wrong artist"),
        collaborators
            .set_track_wanted(artist.id, album_id, track_ids[0], false)
            .await
            .expect("standard track"),
        collaborators
            .set_track_wanted(artist.id, album_id, track_ids[1], true)
            .await
            .expect("bonus track"),
    ];
    let after_want = storage
        .tracks()
        .edition_extras(album_id)
        .await
        .expect("marks after the want");
    let unwanted = collaborators
        .set_track_wanted(artist.id, album_id, track_ids[1], false)
        .await
        .expect("bonus track unwanted");

    assert_eq!(
        (
            [
                TrackWantOutcome::NotFound,
                TrackWantOutcome::OnStandardEdition,
                TrackWantOutcome::Set,
            ],
            std::collections::HashMap::from([(track_ids[1], cider_core::EditionExtra::Wanted)]),
            TrackWantOutcome::Set,
            std::collections::HashMap::from([(track_ids[1], cider_core::EditionExtra::Optional,)]),
        ),
        (
            outcomes,
            after_want,
            unwanted,
            storage
                .tracks()
                .edition_extras(album_id)
                .await
                .expect("marks after the unwant"),
        ),
        "a wrong artist path is not found, a standard-edition track cannot be made \
             optional, the optional bonus is wanted again, and unwanting it makes it optional",
    );
    storage.close().await;
}

#[tokio::test]
async fn getting_the_studio_albums_monitors_as_many_as_the_artists_detail_counted() {
    let (storage, root_id, quality_id, _dir) = seeded_storage().await;
    let artist_id = the_providers_artist(&storage, root_id, quality_id).await;
    for (suffix, title, release_type) in [
        ("01", "Animals", ReleaseType::Album),
        ("02", "An EP", ReleaseType::Ep),
        ("03", "Meddle", ReleaseType::Album),
    ] {
        held_album(&storage, artist_id, album_meta(suffix, title, release_type)).await;
    }
    let collaborators = adding(&storage, fake_provider());
    let lacking = async || {
        collaborators
            .detail(artist_id)
            .await
            .expect("the detail reads")
            .expect("the artist is stored")
            .studio_albums_lacking
    };

    let before = lacking().await;
    let got = collaborators.monitor_studio_albums(artist_id, before).await;
    let after = lacking().await;
    let unknown = collaborators.monitor_studio_albums(404, 2).await;

    assert_eq!(
        (2, Some(2), 0, None, BTreeSet::from([ReleaseType::Album])),
        (
            before,
            got.expect("the albums are monitored"),
            after,
            unknown.expect("no artist is no error"),
            monitored_release_types(&storage, artist_id).await,
        ),
        "the count served is the count monitored, the EP left alone, and no artist answers none",
    );
    storage.close().await;
}

async fn stopped_then_lacking(collaborators: &MusicCollaborators, artist_id: i64) -> u64 {
    collaborators
        .update(
            artist_id,
            &ArtistPatch {
                monitored: Some(false),
                ..ArtistPatch::default()
            },
        )
        .await
        .expect("every album is unmonitored");
    collaborators
        .detail(artist_id)
        .await
        .expect("the detail reads")
        .expect("the artist is stored")
        .studio_albums_lacking
}

#[tokio::test]
async fn a_new_artists_pick_its_page_leaves_out_is_never_a_studio_album_to_get() {
    let (storage, root_id, quality_id, _dir) = seeded_storage().await;
    let default = default_profile(&storage).await;
    let (_, mut request) = add_request(&storage, root_id, quality_id, default);
    let bootleg = album_meta("c1", "Live in Praha", ReleaseType::Album);
    request.release_group = Some(bootleg.mb_id.clone());
    let collaborators = adding(
        &storage,
        fake_provider().with_left_out_release_group(&request.mb_id, bootleg),
    );

    let artist = collaborators
        .add(&request, at(5_000))
        .await
        .expect("the pick is credited to the artist");

    assert_eq!(
        1,
        stopped_then_lacking(&collaborators, artist.id).await,
        "Animals, which the artist page lists, and not the bootleg it leaves out",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_album_added_by_its_id_is_a_studio_album_to_get_only_when_the_artist_page_lists_it() {
    let animals = album_meta("01", "Animals", ReleaseType::Album);
    let bootleg = album_meta("c1", "Live in Praha", ReleaseType::Album);
    for (album, by_the_scan, lacking) in [
        (&animals, false, 1),
        (&bootleg, false, 0),
        (&animals, true, 1),
        (&bootleg, true, 0),
    ] {
        let (storage, root_id, quality_id, _dir) = seeded_storage().await;
        let artist_id = the_providers_artist(&storage, root_id, quality_id).await;
        let artist_mb_id = MbId::try_from(ARTIST_MBID).expect("mbid");
        let collaborators = adding(
            &storage,
            fake_provider().with_left_out_release_group(&artist_mb_id, bootleg.clone()),
        );
        let artist = storage
            .artists()
            .by_id(artist_id)
            .await
            .expect("the artist reads")
            .expect("the artist is stored");

        let stored = if by_the_scan {
            let added = collaborators.add_album(&artist, &album.mb_id).await;
            matches!(added, Ok(Ok(AlbumAdd::Created(_))))
        } else {
            let added = collaborators.add_to_artist(artist_id, &album.mb_id).await;
            matches!(added, Ok(Some(AlbumAddition::Added(_))))
        };

        assert_eq!(
            (true, lacking),
            (
                stored,
                stopped_then_lacking(&collaborators, artist_id).await
            ),
            "{} added by its id, by the scan: {by_the_scan}",
            album.title,
        );
        storage.close().await;
    }
}

#[tokio::test]
async fn a_stale_number_of_studio_albums_monitors_nothing_and_names_todays() {
    let (storage, root_id, quality_id, _dir) = seeded_storage().await;
    let artist_id = the_providers_artist(&storage, root_id, quality_id).await;
    for (suffix, title) in [("01", "Animals"), ("02", "Meddle")] {
        let album = album_meta(suffix, title, ReleaseType::Album);
        held_album(&storage, artist_id, album).await;
    }

    let refused = adding(&storage, fake_provider())
        .monitor_studio_albums(artist_id, 1)
        .await;

    assert!(
        matches!(
            refused,
            Err(ImportError::StudioAlbumsChanged {
                named: 1,
                lacking: 2
            })
        ),
        "one album was named and two lack: {refused:?}",
    );
    assert_eq!(
        BTreeSet::new(),
        monitored_release_types(&storage, artist_id).await,
        "nothing is monitored",
    );
    storage.close().await;
}
