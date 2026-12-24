use std::collections::BTreeSet;
use std::sync::Arc;

use cider_storage::Storage;
use cider_storage::test_util::{TestStorage, at, storage};
use cider_test_support::FakeDownloadClient;
use cider_test_support::mocks::tv_newznab_mock;
use wiremock::MockServer;

use crate::acquire::strategy::{PlanOutcome, TickMetrics};
use crate::acquire::test_support::no_throttle;

use super::super::{MusicCollaborators, music_search_once};
use super::{
    ANIMALS_QUERY, MusicFixture, MusicTorrent, PINK_FLOYD_QUERY, RELEASE_MAGNET, RELEASE_TITLE,
    item, mount_slsk_search, no_clients, numbered_flacs, qbit_router, quiet_collaborators,
    seed_artist_album_tracks, seed_download_client, seed_indexer, seed_soulseek_indexer,
    serve_empty_searches, serve_music_answers,
};

async fn search_seeded_album(answers: &[(Option<&str>, &[MusicTorrent<'_>])]) -> PlanOutcome {
    search_seeded_album_on(&serve_music_answers(answers).await).await
}

async fn search_seeded_album_on(fixture: &MusicFixture) -> PlanOutcome {
    use crate::acquire::strategy::MediaAcquisition as _;

    let TestStorage { storage, dir: _dir } = storage().await;
    let (artist_id, _album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
    seed_indexer(&storage, "primary", &fixture.indexer).await;
    let collaborators = quiet_collaborators(&storage);
    let strategy = super::super::MusicAcquisition::new(collaborators.as_ref(), &no_clients());
    let artist = storage
        .artists()
        .by_id(artist_id)
        .await
        .expect("the seeded artist is readable")
        .expect("the seeded artist exists");
    let subs = strategy
        .plan(&artist, at(10_000))
        .await
        .expect("the artist plans");
    let sub = subs.first().expect("the seeded album is planned");

    let found = strategy
        .search(sub, None, at(10_000))
        .await
        .expect("the album search succeeds");
    storage.close().await;
    found.value
}

// The album's name check refused every torrent the search found, and the
// artist fallback found no pack: the search says so, with the count and
// the first five refused titles, instead of returning nothing.
#[tokio::test]
async fn an_album_search_whose_every_torrent_is_another_album_is_refused() {
    let other_albums = [
        ("meddle", "Pink Floyd - Meddle (1971) [FLAC]", 160),
        (
            "animals-live",
            "Pink Floyd - Animals (Live In Oakland 1977) [FLAC]",
            150,
        ),
        ("wish", "Pink Floyd - Wish You Were Here (1975) [FLAC]", 140),
        ("the-wall", "Pink Floyd - The Wall (1979) [FLAC]", 130),
        (
            "dark-side",
            "Pink Floyd - The Dark Side Of The Moon (1973) [FLAC]",
            120,
        ),
        (
            "obscured",
            "Pink Floyd - Obscured By Clouds (1972) [FLAC]",
            110,
        ),
    ]
    .map(|(slug, title, seeders)| MusicTorrent {
        slug,
        title,
        seeders,
        files: numbered_flacs(&["Track 1", "Track 2"]),
    });

    let found = search_seeded_album(&[
        (Some(ANIMALS_QUERY), &other_albums),
        (Some(PINK_FLOYD_QUERY), &[]),
    ])
    .await;

    let PlanOutcome::Refused {
        candidates,
        sample_titles,
    } = found
    else {
        panic!("a search whose every torrent is another album is refused");
    };
    let served: BTreeSet<&str> = other_albums.iter().map(|torrent| torrent.title).collect();
    let sampled: BTreeSet<&str> = sample_titles.iter().map(String::as_str).collect();
    assert_eq!(
        (6, 5, 5, true),
        (
            candidates,
            sample_titles.len(),
            sampled.len(),
            sampled.is_subset(&served),
        ),
        "every torrent found is counted and five distinct served titles are kept: {sample_titles:?}",
    );
}

// A torrent named for the album whose `.torrent` could not be fetched was
// never shown to be another album: the search is not a refusal.
#[tokio::test]
async fn an_album_search_whose_named_torrent_cannot_be_read_is_unconfirmed() {
    let named = [MusicTorrent {
        slug: "animals",
        title: "Pink Floyd - Animals (1977) [FLAC]",
        seeders: 100,
        files: numbered_flacs(&["Track 1", "Track 2"]),
    }];
    let fixture =
        serve_music_answers(&[(Some(ANIMALS_QUERY), &named), (Some(PINK_FLOYD_QUERY), &[])]).await;
    fixture.tracker.reset().await;

    let found = search_seeded_album_on(&fixture).await;

    assert!(
        matches!(found, PlanOutcome::Unconfirmed { candidates: 1 }),
        "an album whose file list could not be read is unconfirmed, not refused as another album",
    );
}

#[tokio::test]
async fn an_album_search_that_finds_no_torrent_returns_no_release() {
    let found = search_seeded_album(&[(None, &[])]).await;

    assert!(
        matches!(&found, PlanOutcome::Releases(releases) if releases.is_empty()),
        "a search that found nothing is no release, not a refusal",
    );
}

// The indexer answered with a release that the album's quality profile
// refuses: the search found something, so it is recorded as every release
// refused, never as the indexers finding nothing.
#[tokio::test]
async fn an_album_search_whose_every_release_is_out_of_profile_is_not_no_results() {
    use cider_storage::ActivitySubject;

    let TestStorage { storage, dir: _dir } = storage().await;
    let (_artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
    seed_download_client(&storage).await;
    let indexer = tv_newznab_mock("Pink Floyd - Animals (1977) [AAC]", RELEASE_MAGNET).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let collaborators = quiet_collaborators(&storage);
    let client = FakeDownloadClient::new();

    let _metrics = music_search_once(&collaborators, &qbit_router(&client), no_throttle(), || {
        at(10_000)
    })
    .await;

    let reason = storage
        .activity_events()
        .latest_search_outcome(&[ActivitySubject::Album(album_id)])
        .await
        .expect("the outcome reads back")
        .map(|stored| stored.outcome.reason().as_str());
    assert_eq!(
        Some("all_refused"),
        reason,
        "a search whose only release fell outside the profile refused it",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_album_tick_with_no_indexer_does_nothing() {
    use cider_storage::{ActivitySubject, TargetSearchOutcome};

    let TestStorage { storage, dir: _dir } = storage().await;
    let (artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
    let collaborators = quiet_collaborators(&storage);
    let clients = item::soulseek_fake(&FakeDownloadClient::new());
    let read = || {
        let storage = storage.clone();
        async move {
            let outcome = storage
                .activity_events()
                .latest_search_outcome(&[ActivitySubject::Album(album_id)])
                .await
                .expect("the outcome reads back")
                .map(|stored| stored.outcome);
            let searched = storage
                .albums()
                .last_searched(artist_id)
                .await
                .expect("the stamps read")
                .get(&album_id)
                .copied();
            let empty = storage
                .albums()
                .empty_search_cycles(album_id)
                .await
                .expect("the count reads");
            (outcome, searched, empty)
        }
    };

    let idle = music_search_once(&collaborators, &clients, no_throttle(), || at(10_000)).await;
    let after_idle = read().await;
    let slskd = item::slskd_answering(&[]).await;
    seed_soulseek_indexer(&storage, &slskd).await;
    let searched = music_search_once(&collaborators, &clients, no_throttle(), || at(20_000)).await;

    assert_eq!(
        (
            (TickMetrics::default(), (None, None, Some(0))),
            (
                1,
                (
                    Some(TargetSearchOutcome::NoResults),
                    Some(at(20_000)),
                    Some(1)
                )
            ),
        ),
        ((idle, after_idle), (searched.considered, read().await)),
        "with no indexer the tick searches, stamps, counts and records nothing; once one is \
             enabled it searches and records as before",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_album_search_outcome_is_recorded_on_the_album() {
    use cider_storage::{ActivitySubject, TargetSearchOutcome};

    use crate::acquire::strategy::MediaAcquisition as _;

    let TestStorage { storage, dir: _dir } = storage().await;
    let (artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
    let collaborators = quiet_collaborators(&storage);
    let strategy = super::super::MusicAcquisition::new(collaborators.as_ref(), &no_clients());
    let artist = storage
        .artists()
        .by_id(artist_id)
        .await
        .expect("the seeded artist is readable")
        .expect("the seeded artist exists");
    let subs = strategy
        .plan(&artist, at(10_000))
        .await
        .expect("the artist plans");
    let sub = subs.first().expect("the seeded album is planned");
    let outcome = TargetSearchOutcome::AllIdentityRejected {
        candidates: 1,
        sample_titles: vec!["Pink Floyd - Meddle (1971) [FLAC]".to_owned()],
    };

    strategy
        .record_search_outcome(sub, &outcome.clone().into(), at(10_000))
        .await
        .expect("the outcome is recorded");

    let stored = storage
        .activity_events()
        .latest_search_outcome(&[ActivitySubject::Album(album_id)])
        .await
        .expect("the outcome reads back")
        .expect("the album has an outcome");
    assert_eq!(
        (ActivitySubject::Album(album_id), at(10_000), outcome),
        (stored.subject, stored.at, stored.outcome),
        "the outcome is stored on the searched album",
    );
    storage.close().await;
}

async fn first_album_sub(
    storage: &Storage,
    artist_id: i64,
) -> (Arc<MusicCollaborators>, super::super::AlbumSub) {
    use crate::acquire::strategy::MediaAcquisition as _;

    let collaborators = quiet_collaborators(storage);
    let artist = storage
        .artists()
        .by_id(artist_id)
        .await
        .expect("the seeded artist is readable")
        .expect("the seeded artist exists");
    let sub = super::super::MusicAcquisition::new(collaborators.as_ref(), &no_clients())
        .plan(&artist, at(10_000))
        .await
        .expect("the artist plans")
        .into_iter()
        .next()
        .expect("the seeded album is planned");
    (collaborators, sub)
}

#[tokio::test]
async fn an_album_search_that_found_nothing_counts_an_empty_cycle() {
    use cider_storage::TargetSearchOutcome;

    use crate::acquire::strategy::MediaAcquisition as _;

    let TestStorage { storage, dir: _dir } = storage().await;
    let (artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
    let (collaborators, sub) = first_album_sub(&storage, artist_id).await;
    let strategy = super::super::MusicAcquisition::new(collaborators.as_ref(), &no_clients());

    for outcome in [
        TargetSearchOutcome::NoResults,
        TargetSearchOutcome::NoResults,
        TargetSearchOutcome::AllJudged { candidates: 2 },
    ] {
        // As the loop runs a considered album: its outcome, then its stamp.
        strategy
            .record_search_outcome(&sub, &outcome.clone().into(), at(10_000))
            .await
            .expect("the outcome is recorded");
        strategy
            .mark_sub_searched(&sub, at(10_000))
            .await
            .expect("the album is stamped");
    }

    assert_eq!(
        3,
        storage
            .albums()
            .empty_search_cycles(album_id)
            .await
            .expect("the count reads")
            .expect("the album exists"),
        "each album search that found nothing counts one empty cycle, a repeated reason \
             included",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_errored_album_search_neither_counts_nor_resets() {
    use cider_storage::TargetSearchOutcome;

    use crate::acquire::strategy::MediaAcquisition as _;

    let TestStorage { storage, dir: _dir } = storage().await;
    let (artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
    let (collaborators, sub) = first_album_sub(&storage, artist_id).await;
    let strategy = super::super::MusicAcquisition::new(collaborators.as_ref(), &no_clients());
    storage
        .albums()
        .count_empty_search_cycle(album_id)
        .await
        .expect("an empty search is counted");

    for outcome in [
        TargetSearchOutcome::SearchError,
        TargetSearchOutcome::AvailabilityBlocked,
        TargetSearchOutcome::Grabbed {
            candidates: 1,
            release_title: RELEASE_TITLE.to_owned(),
        },
        TargetSearchOutcome::GrabError {
            candidates: 1,
            release_title: RELEASE_TITLE.to_owned(),
        },
    ] {
        strategy
            .record_search_outcome(&sub, &outcome.clone().into(), at(10_000))
            .await
            .expect("the outcome is recorded");
        strategy
            .mark_sub_searched(&sub, at(10_000))
            .await
            .expect("the album is stamped");
    }

    assert_eq!(
        1,
        storage
            .albums()
            .empty_search_cycles(album_id)
            .await
            .expect("the count reads")
            .expect("the album exists"),
        "an errored or gated search and a grab at search time leave the count as it was",
    );
    storage.close().await;
}

#[tokio::test]
async fn an_album_search_that_missed_a_source_counts_its_cycle_after_two_such_searches() {
    use cider_storage::{SearchEnd, SourceNames, TargetSearchOutcome};

    use crate::acquire::strategy::MediaAcquisition as _;

    let TestStorage { storage, dir: _dir } = storage().await;
    let (artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
    let (collaborators, sub) = first_album_sub(&storage, artist_id).await;
    let strategy = super::super::MusicAcquisition::new(collaborators.as_ref(), &no_clients());
    let missed = || SourceNames::new(["The Pirate Bay"]);
    let ends = [
        SearchEnd::from(TargetSearchOutcome::SourcesUnavailable { sources: missed() }),
        SearchEnd::new(TargetSearchOutcome::NoResults, missed()),
        SearchEnd::new(TargetSearchOutcome::AllRefused { candidates: 2 }, missed()),
        SearchEnd::from(TargetSearchOutcome::NoResults),
    ];
    let mut counts = Vec::new();
    for end in ends {
        strategy
            .record_search_outcome(&sub, &end, at(10_000))
            .await
            .expect("the outcome is recorded");
        strategy
            .mark_sub_searched(&sub, at(10_000))
            .await
            .expect("the album is stamped");
        counts.push(
            storage
                .albums()
                .empty_search_cycles(album_id)
                .await
                .expect("the count reads")
                .expect("the album exists"),
        );
    }

    assert_eq!(
        vec![0, 0, 1, 2],
        counts,
        "a search no source could answer counts nothing, one that missed a source counts \
             once the two searches before it missed one too, and one that missed none counts",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_loop_search_that_found_nothing_counts_an_empty_cycle() {
    use cider_storage::ActivitySubject;

    let TestStorage { storage, dir: _dir } = storage().await;
    let (_artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
    let indexer = serve_empty_searches(std::time::Duration::ZERO, std::time::Duration::ZERO).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let collaborators = quiet_collaborators(&storage);

    let _metrics =
        music_search_once(&collaborators, &no_clients(), no_throttle(), || at(10_000)).await;

    let reason = storage
        .activity_events()
        .latest_search_outcome(&[ActivitySubject::Album(album_id)])
        .await
        .expect("the outcome reads back")
        .map(|stored| stored.outcome.reason().as_str());
    assert_eq!(
        (Some("no_results"), 1),
        (
            reason,
            storage
                .albums()
                .empty_search_cycles(album_id)
                .await
                .expect("the count reads")
                .expect("the album exists"),
        ),
        "the loop's album search that found nothing counts one empty cycle",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_search_missing_that_found_nothing_counts_no_empty_cycle() {
    use cider_storage::ActivitySubject;

    let TestStorage { storage, dir: _dir } = storage().await;
    let (artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
    let indexer = serve_empty_searches(std::time::Duration::ZERO, std::time::Duration::ZERO).await;
    seed_indexer(&storage, "primary", &indexer).await;
    let collaborators = quiet_collaborators(&storage);
    let artist = storage
        .artists()
        .by_id(artist_id)
        .await
        .expect("the seeded artist is readable")
        .expect("the seeded artist exists");

    let summary = super::super::search_artist_missing_now(
        collaborators.as_ref(),
        &no_clients(),
        &artist,
        at(10_000),
    )
    .await;

    let reason = storage
        .activity_events()
        .latest_search_outcome(&[ActivitySubject::Album(album_id)])
        .await
        .expect("the outcome reads back")
        .map(|stored| stored.outcome.reason().as_str());
    assert_eq!(
        (1, Some("no_results"), 0),
        (
            summary.considered,
            reason,
            storage
                .albums()
                .empty_search_cycles(album_id)
                .await
                .expect("the count reads")
                .expect("the album exists"),
        ),
        "an operator's search-missing that found nothing records its outcome and counts no \
             empty cycle",
    );
    storage.close().await;
}

// A search none of whose indexers answered — the album search and the
// artist fallback after it — found nothing because it never got an answer:
// it is a search error, not "no results".
#[tokio::test]
async fn an_album_search_no_indexer_answered_is_a_search_error() {
    use cider_storage::{ActivitySubject, TargetSearchOutcome};

    let TestStorage { storage, dir: _dir } = storage().await;
    let (_artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
    let broken = cider_test_support::mocks::failing_newznab_mock().await;
    seed_indexer(&storage, "broken", &broken).await;
    let collaborators = quiet_collaborators(&storage);

    let metrics =
        music_search_once(&collaborators, &no_clients(), no_throttle(), || at(10_000)).await;

    let outcome = storage
        .activity_events()
        .latest_search_outcome(&[ActivitySubject::Album(album_id)])
        .await
        .expect("the outcome reads back")
        .map(|stored| stored.outcome);
    assert_eq!(
        (
            TickMetrics {
                considered: 1,
                errored: 1,
                ..TickMetrics::default()
            },
            Some(TargetSearchOutcome::SearchError),
        ),
        (metrics, outcome),
        "the search whose only indexer failed is errored and recorded as a search error",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_failed_soulseek_leg_fails_the_loops_album_search() {
    use cider_storage::{ActivitySubject, TargetSearchOutcome};

    let TestStorage { storage, dir: _dir } = storage().await;
    let (_artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
    let torrent = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
    seed_indexer(&storage, "primary", &torrent).await;
    let search_server = MockServer::start().await;
    mount_slsk_search(&search_server).await;
    seed_soulseek_indexer(&storage, &search_server).await;
    // The leg records each matched folder's file count, so it fails here.
    cider_test_support::drop_table(&storage, "soulseek_match_expectations").await;
    let collaborators = quiet_collaborators(&storage);

    let metrics =
        music_search_once(&collaborators, &no_clients(), no_throttle(), || at(10_000)).await;

    let outcome = storage
        .activity_events()
        .latest_search_outcome(&[ActivitySubject::Album(album_id)])
        .await
        .expect("the outcome reads back")
        .map(|stored| stored.outcome);
    assert_eq!(
        (
            TickMetrics {
                considered: 1,
                errored: 1,
                ..TickMetrics::default()
            },
            Some(TargetSearchOutcome::SearchError),
        ),
        (metrics, outcome),
        "the torrent release the search found is not offered past the failed Soulseek leg",
    );
    storage.close().await;
}

// An indexer that fails hides none of the others' releases, and the album
// picker names it, so the operator sees whose releases are missing.
#[tokio::test]
async fn the_album_picker_names_a_failed_indexer_beside_the_releases_of_the_others() {
    use cider_api::music_routes::port::ArtistLibrary;
    use cider_search::IndexerFailureView;
    use cider_test_support::mocks::{NEWZNAB_ERROR_REASON, newznab_error_mock};

    let TestStorage { storage, dir: _dir } = storage().await;
    let (artist_id, album_id, _track_ids) = seed_artist_album_tracks(&storage, 2).await;
    let indexer = tv_newznab_mock(RELEASE_TITLE, RELEASE_MAGNET).await;
    let broken = newznab_error_mock().await;
    seed_indexer(&storage, "primary", &indexer).await;
    seed_indexer(&storage, "broken", &broken).await;
    let collaborators = quiet_collaborators(&storage);

    let found = ArtistLibrary::search_album(collaborators.as_ref(), artist_id, album_id)
        .await
        .expect("the picker search succeeds");

    assert_eq!(
        (
            vec![RELEASE_TITLE.to_owned()],
            vec![IndexerFailureView {
                indexer: "broken".to_owned(),
                reason: NEWZNAB_ERROR_REASON.to_owned(),
            }],
        ),
        (
            found
                .releases
                .into_iter()
                .map(|release| release.title)
                .collect::<Vec<_>>(),
            found.failures,
        ),
        "the answering indexer's release is offered and the failed indexer named",
    );
    storage.close().await;
}
