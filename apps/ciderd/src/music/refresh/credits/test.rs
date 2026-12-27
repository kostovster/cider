use std::sync::Arc;
use std::time::Duration;

use cider_common::base_url::BaseUrl;
use cider_core::{AlbumEdition, MbId, ReleaseType, TrackMetadata, VARIOUS_ARTISTS_MBID};
use cider_events::NoopLibraryPublisher;
use cider_metadata::musicbrainz::{MusicBrainzConfig, MusicBrainzProvider};
use cider_search::AdapterCache;
use cider_storage::test_util::{self, Placement, TestStorage, at, storage};
use cider_storage::{EditionTrack, NewAlbum, NewArtist, Storage};
use cider_test_support::fake_music_metadata::MusicCall;
use cider_test_support::{FakeFailure, FakeMusicMetadataProvider};
use jiff::SignedDuration;
use serde_json::Value;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::music::run_track_refresh_loop;
use crate::music::test::{collaborators_with, music_quality_profile, quiet_bus};

use super::{ALBUMS_PER_TICK, AskedCredits};

const RELEASE: &str = "24036e7c-ef22-40db-a688-d30f2b9f4b44";

fn mbid(raw: &str) -> MbId {
    MbId::try_from(raw).expect("mbid")
}

fn release_group(n: usize) -> MbId {
    mbid(&format!("44444444-4444-4444-8444-{n:012}"))
}

fn recording(n: usize) -> MbId {
    mbid(&format!("33333333-3333-4333-8333-{n:012}"))
}

fn listed(number: u16, recording: MbId, credit: &str) -> TrackMetadata {
    TrackMetadata {
        mb_id: Some(recording),
        disc_number: 1,
        track_number: number,
        title: "Listed".to_owned(),
        artist_credit: credit.to_owned(),
        duration_ms: None,
    }
}

async fn seed_various_artists(storage: &Storage) -> i64 {
    let placement = Placement::seed(storage, "/music", music_quality_profile()).await;
    let profile = storage
        .metadata_profiles()
        .default_profile()
        .await
        .expect("the default profile")
        .id;
    storage
        .artists()
        .create(&NewArtist {
            mb_id: Some(mbid(VARIOUS_ARTISTS_MBID)),
            added_at: at(2),
            ..test_util::new_artist("Various Artists", placement, profile)
        })
        .await
        .expect("the artist")
        .id
}

fn release(n: usize) -> MbId {
    mbid(&format!("22222222-2222-4222-8222-{n:012}"))
}

fn release_path(n: usize) -> String {
    format!("release/{}", release(n).as_str())
}

fn recording_path(n: usize) -> String {
    format!("recording/{}", recording(n).as_str())
}

fn credit() -> Value {
    serde_json::json!([{ "name": "Low", "joinphrase": "" }])
}

fn failures() -> [ResponseTemplate; 3] {
    [
        ResponseTemplate::new(400),
        ResponseTemplate::new(500),
        ResponseTemplate::new(200).set_body_string("<html>no JSON</html>"),
    ]
}

async fn musicbrainz(answers: Vec<(String, ResponseTemplate)>) -> MockServer {
    let server = MockServer::start().await;
    for (below, answer) in answers {
        Mock::given(method("GET"))
            .and(path(format!("/ws/2/{below}")))
            .respond_with(answer)
            .mount(&server)
            .await;
    }
    server
}

// MusicBrainz is asked once per request, never again by itself.
fn provider_of(server: &MockServer) -> MusicBrainzProvider {
    let config = MusicBrainzConfig::new("cider-test/0.0 ( test@example.com )".to_owned())
        .expect("the user agent is accepted")
        .with_base_url(
            BaseUrl::parse(&format!("{}/ws/2/", server.uri())).expect("the server's address"),
        );
    MusicBrainzProvider::create_with_retry(config, cider_http::test_util::fast_retry(1))
        .expect("the provider builds")
}

async fn asks(server: &MockServer, below: &str) -> usize {
    server
        .received_requests()
        .await
        .expect("request recording is on")
        .iter()
        .filter(|request| request.url.path().ends_with(below))
        .count()
}

async fn seed_compilation(
    storage: &Storage,
    artist_id: i64,
    n: usize,
    edition: &AlbumEdition,
    recordings: &[MbId],
) -> i64 {
    let album_id = storage
        .albums()
        .create(&NewAlbum {
            artist_id,
            mb_id: Some(release_group(n)),
            title: format!("Compilation {n}"),
            release_type: ReleaseType::Compilation,
            released_at: None,
            monitored: false,
        })
        .await
        .expect("the album")
        .id;
    let tracks: Vec<EditionTrack> = (1..)
        .zip(recordings)
        .map(|(track_number, recording)| EditionTrack {
            mb_id: Some(recording.clone()),
            disc_number: 1,
            track_number,
            title: "Stored".to_owned(),
            duration_ms: None,
            artist_credit: None,
            optional: false,
        })
        .collect();
    storage
        .tracks()
        .populate_edition(album_id, edition, &tracks, at(3))
        .await
        .expect("the tracks");
    for track in storage
        .tracks()
        .by_album(album_id)
        .await
        .expect("the tracks read")
    {
        storage
            .track_files()
            .insert(&test_util::track_file(
                track.id,
                format!("/music/Compilations/{n}/{}.flac", track.track_number),
                1,
                None,
                None,
                at(4),
            ))
            .await
            .expect("the file");
    }
    album_id
}

async fn credits(storage: &Storage, album_id: i64) -> Vec<Option<String>> {
    let mut credits = storage
        .tracks()
        .artist_credits(album_id)
        .await
        .expect("the credits read");
    storage
        .tracks()
        .by_album(album_id)
        .await
        .expect("the tracks read")
        .into_iter()
        .map(|track| credits.remove(&track.id))
        .collect()
}

fn known(credits: &[&str]) -> Vec<Option<String>> {
    credits
        .iter()
        .map(|credit| Some((*credit).to_owned()))
        .collect()
}

#[tokio::test]
async fn an_unmonitored_compilation_takes_its_own_edition_s_credits_by_recording() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_various_artists(&storage).await;
    let recordings = [recording(1), recording(2), recording(1)];
    let standard =
        seed_compilation(&storage, artist, 1, &AlbumEdition::Standard, &recordings).await;
    let release = AlbumEdition::Release(mbid(RELEASE));
    let named = seed_compilation(&storage, artist, 2, &release, &recordings[..1]).await;
    let provider = FakeMusicMetadataProvider::new()
        .with_tracks(
            &release_group(1),
            vec![
                listed(1, recording(1), "Low"),
                listed(3, recording(1), "Low feat. Dirty Three"),
                listed(9, recording(2), "Beck"),
            ],
        )
        .with_tracks(
            &release_group(2),
            vec![listed(1, recording(1), "Of the standard edition")],
        )
        .with_tracks(
            &mbid(RELEASE),
            vec![listed(1, recording(1), "Of its release")],
        );

    AskedCredits::default()
        .fill_missing(&storage, &provider, at(10_000))
        .await;

    assert_eq!(
        (
            known(&["Low", "Beck", "Low feat. Dirty Three"]),
            known(&["Of its release"]),
        ),
        (
            credits(&storage, standard).await,
            credits(&storage, named).await,
        ),
        "a recording listed twice speaks by the listing at the track's slot, one listed at \
         another slot by its recording alone; an album filled from a release reads that one",
    );
}

#[tokio::test]
async fn a_compilation_its_tracklist_leaves_uncredited_is_asked_once() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_various_artists(&storage).await;
    let recordings = [recording(1), recording(2)];
    for n in [2, 3] {
        seed_compilation(&storage, artist, n, &AlbumEdition::Standard, &recordings).await;
    }
    let half = seed_compilation(&storage, artist, 1, &AlbumEdition::Standard, &recordings).await;
    let provider = FakeMusicMetadataProvider::new()
        .with_tracks(&release_group(1), vec![listed(1, recording(1), "Low")])
        .with_tracks(&release_group(3), Vec::new())
        .failing_first(MusicCall::AlbumTracks, FakeFailure::NotFound, 1);
    let mut asked = AskedCredits::default();

    asked.fill_missing(&storage, &provider, at(10_000)).await;
    asked.fill_missing(&storage, &provider, at(10_000)).await;

    assert_eq!(
        (vec![Some("Low".to_owned()), None], 3),
        (
            credits(&storage, half).await,
            provider.calls(MusicCall::AlbumTracks),
        ),
        "a release group the provider does not know, an empty tracklist and one lacking a \
         stored recording are each asked on the first tick only, and none holds the next up",
    );
}

#[tokio::test]
async fn a_track_its_tracklist_lacks_takes_its_recording_s_credit() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_various_artists(&storage).await;
    let album = seed_compilation(
        &storage,
        artist,
        1,
        &AlbumEdition::Standard,
        &[recording(1), recording(2), recording(3), recording(4)],
    )
    .await;
    let provider = FakeMusicMetadataProvider::new()
        .with_tracks(&release_group(1), vec![listed(1, recording(1), "Low")])
        .with_recording_credit(&recording(2), Some("Beck"))
        .with_recording_credit(&recording(3), None)
        .failing_first(MusicCall::RecordingCredit, FakeFailure::RateLimited, 1);
    let mut asked = AskedCredits::default();

    let mut ticks = Vec::new();
    for _tick in 0..4 {
        asked.fill_missing(&storage, &provider, at(10_000)).await;
        ticks.push((
            provider.calls(MusicCall::AlbumTracks),
            provider.calls(MusicCall::RecordingCredit),
            credits(&storage, album).await.into_iter().flatten().count(),
        ));
    }

    assert_eq!(
        (
            vec![(1, 0, 1), (1, 1, 1), (1, 4, 2), (1, 4, 2)],
            vec![Some("Low".to_owned()), Some("Beck".to_owned()), None, None],
        ),
        (ticks, credits(&storage, album).await),
        "the tracklist is read first; the recordings it lacks are asked on the next ticks, \
         again after an unanswered one, and one without a credit or unknown only once",
    );
}

#[tokio::test]
async fn a_tick_asks_at_most_its_bound_and_the_rest_wait_for_the_next() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_various_artists(&storage).await;
    let count = ALBUMS_PER_TICK + 1;
    let mut provider = FakeMusicMetadataProvider::new();
    let mut last = 0;
    for n in 0..count {
        last = seed_compilation(
            &storage,
            artist,
            n,
            &AlbumEdition::Standard,
            &[recording(n)],
        )
        .await;
        provider = provider.with_tracks(&release_group(n), vec![listed(1, recording(n), "Low")]);
    }
    let mut asked = AskedCredits::default();

    asked.fill_missing(&storage, &provider, at(10_000)).await;
    let first = (
        provider.calls(MusicCall::AlbumTracks),
        credits(&storage, last).await,
    );
    asked.fill_missing(&storage, &provider, at(10_000)).await;

    assert_eq!(
        ((ALBUMS_PER_TICK, vec![None]), (count, known(&["Low"]))),
        (
            first,
            (
                provider.calls(MusicCall::AlbumTracks),
                credits(&storage, last).await,
            ),
        ),
        "the first tick asks its bound, the second the one left",
    );
}

#[tokio::test]
async fn an_unanswered_compilation_ends_the_tick_and_is_asked_again() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_various_artists(&storage).await;
    let mut albums = Vec::new();
    let mut provider = FakeMusicMetadataProvider::new();
    for n in [1, 2] {
        albums.push(
            seed_compilation(
                &storage,
                artist,
                n,
                &AlbumEdition::Standard,
                &[recording(n)],
            )
            .await,
        );
        provider = provider.with_tracks(&release_group(n), vec![listed(1, recording(n), "Low")]);
    }
    let provider = provider.failing_first(MusicCall::AlbumTracks, FakeFailure::RateLimited, 1);
    let mut asked = AskedCredits::default();

    asked.fill_missing(&storage, &provider, at(10_000)).await;
    let first = provider.calls(MusicCall::AlbumTracks);
    asked.fill_missing(&storage, &provider, at(10_000)).await;

    assert_eq!(
        (1, 3, vec![known(&["Low"]); 2]),
        (
            first,
            provider.calls(MusicCall::AlbumTracks),
            vec![
                credits(&storage, albums[0]).await,
                credits(&storage, albums[1]).await,
            ],
        ),
        "the unanswered album ends its tick; the next tick asks both",
    );
}

#[tokio::test]
async fn a_compilation_musicbrainz_keeps_failing_on_holds_up_no_other() {
    for failure in failures() {
        let case = format!("{failure:?}");
        let TestStorage { storage, dir: _dir } = storage().await;
        let artist = seed_various_artists(&storage).await;
        let mut albums = Vec::new();
        for n in [1, 2] {
            let edition = AlbumEdition::Release(release(n));
            albums.push(seed_compilation(&storage, artist, n, &edition, &[recording(n)]).await);
        }
        let answered = ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": release(2).as_str(),
            "title": "Compilation 2",
            "media": [{ "position": 1, "tracks": [{
                "number": "1", "position": 1, "title": "Listed", "length": 200_000,
                "recording": { "id": recording(2).as_str(), "title": "Listed" },
                "artist-credit": credit()
            }] }]
        }));
        let server = musicbrainz(vec![
            (release_path(1), failure),
            (release_path(2), answered),
        ])
        .await;
        let provider = provider_of(&server);
        let mut asked = AskedCredits::default();

        for tick in 0..3 {
            let now = at(10_000) + SignedDuration::from_mins(15 * tick);
            asked.fill_missing(&storage, &provider, now).await;
        }

        assert_eq!(
            (1, known(&["Low"])),
            (
                asks(&server, &release_path(1)).await,
                credits(&storage, albums[1]).await,
            ),
            "the failing one is asked once within the hour, the one behind it answered: {case}",
        );
    }
}

#[tokio::test]
async fn a_recording_musicbrainz_keeps_failing_on_holds_up_no_other() {
    for failure in failures() {
        let case = format!("{failure:?}");
        let TestStorage { storage, dir: _dir } = storage().await;
        let artist = seed_various_artists(&storage).await;
        let edition = AlbumEdition::Release(release(1));
        let recordings = [recording(1), recording(2)];
        let album = seed_compilation(&storage, artist, 1, &edition, &recordings).await;
        let answered = ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": recording(2).as_str(), "title": "Listed", "length": 200_000,
            "artist-credit": credit(), "releases": []
        }));
        let server = musicbrainz(vec![
            (recording_path(1), failure),
            (recording_path(2), answered),
        ])
        .await;
        let provider = provider_of(&server);
        let mut asked = AskedCredits::default();

        // The tracklist, which MusicBrainz does not know, then the recordings.
        for tick in 0..4 {
            let now = at(10_000) + SignedDuration::from_mins(15 * tick);
            asked.fill_missing(&storage, &provider, now).await;
        }

        assert_eq!(
            (1, vec![None, Some("Low".to_owned())]),
            (
                asks(&server, &recording_path(1)).await,
                credits(&storage, album).await,
            ),
            "the failing one is asked once within the hour, the one behind it answered: {case}",
        );
    }
}

#[tokio::test]
async fn a_compilation_that_keeps_failing_is_asked_ever_more_seldom_and_at_least_daily() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_various_artists(&storage).await;
    let edition = AlbumEdition::Standard;
    seed_compilation(&storage, artist, 1, &edition, &[recording(1)]).await;
    let provider = FakeMusicMetadataProvider::new().failing(
        MusicCall::AlbumTracks,
        FakeFailure::Unreachable("Bad Gateway".to_owned()),
    );
    let mut asked = AskedCredits::default();

    let mut hours = Vec::new();
    for tick in 0..4 * 24 * 4 {
        let now = at(10_000) + SignedDuration::from_mins(15 * tick);
        asked.fill_missing(&storage, &provider, now).await;
        if hours.len() < provider.calls(MusicCall::AlbumTracks) {
            hours.push(tick / 4);
        }
    }

    assert_eq!(
        vec![0, 1, 3, 7, 15, 31, 55, 79],
        hours,
        "the waits are one hour, two, four, eight and sixteen, then a day each",
    );
}

#[tokio::test]
async fn a_rate_limit_leaves_a_failed_compilation_where_it_was() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_various_artists(&storage).await;
    let edition = AlbumEdition::Standard;
    let album = seed_compilation(&storage, artist, 1, &edition, &[recording(1)]).await;
    let provider = |failure| {
        FakeMusicMetadataProvider::new()
            .with_tracks(&release_group(1), vec![listed(1, recording(1), "Low")])
            .failing_first(MusicCall::AlbumTracks, failure, 1)
    };
    let away = provider(FakeFailure::Unreachable("Bad Gateway".to_owned()));
    let busy = provider(FakeFailure::RateLimited);
    let after = |minutes| at(10_000) + SignedDuration::from_mins(minutes);
    let mut asked = AskedCredits::default();

    asked.fill_missing(&storage, &away, after(0)).await;
    asked.fill_missing(&storage, &busy, after(60)).await;
    asked.fill_missing(&storage, &busy, after(75)).await;

    assert_eq!(
        (2, known(&["Low"])),
        (
            busy.calls(MusicCall::AlbumTracks),
            credits(&storage, album).await,
        ),
        "the tick after the rate limit asks again, not one two hours later",
    );
}

#[tokio::test]
async fn the_track_refresh_loop_fills_the_credits_on_its_first_tick() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_various_artists(&storage).await;
    let album = seed_compilation(
        &storage,
        artist,
        1,
        &AlbumEdition::Standard,
        &[recording(1)],
    )
    .await;
    let provider = FakeMusicMetadataProvider::new()
        .with_tracks(&release_group(1), vec![listed(1, recording(1), "Low")]);
    let (bus, _dispatcher) = quiet_bus();
    let collaborators = collaborators_with(&storage, provider, bus, AdapterCache::default());

    let filled = tokio::time::timeout(Duration::from_secs(20), async {
        tokio::select! {
            () = run_track_refresh_loop(Arc::new(collaborators), Arc::new(NoopLibraryPublisher)) => {}
            () = async {
                while credits(&storage, album).await != known(&["Low"]) {
                    tokio::task::yield_now().await;
                }
            } => {}
        }
    })
    .await;

    assert!(
        filled.is_ok(),
        "the loop's tick stores the compilation's credit"
    );
}
