use cider_core::{
    AlbumMetadata, ArtistMetadata, EditionSummary, Editions, MbId, PartialDate, ReleaseType,
    TrackMetadata,
};
use cider_metadata::{MetadataError, MusicMetadataProviderCore, ReleaseGroupLookup, TrackListings};

use super::{FakeMusicMetadataProvider, MusicCall};
use crate::fake_script::FakeFailure;

const ARTIST_MBID: &str = "a74b1b7f-71a5-4011-9441-d0b5e4122711";
const OTHER_ARTIST_MBID: &str = "b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d";
const RG_MBID: &str = "b1392450-e666-3926-a536-22c65f834433";

fn mbid(raw: &str) -> MbId {
    MbId::try_from(raw).expect("fixture mbid")
}

fn artist(mb_id: &str, name: &str) -> ArtistMetadata {
    ArtistMetadata {
        mb_id: mbid(mb_id),
        name: name.to_owned(),
        sort_name: Some(name.to_owned()),
        disambiguation: None,
        country: Some("GB".to_owned()),
        genres: Vec::new(),
        wikidata_qid: None,
    }
}

fn provider() -> FakeMusicMetadataProvider {
    FakeMusicMetadataProvider::new()
        .with_artist(artist(ARTIST_MBID, "Radiohead"))
        .with_artist(artist(OTHER_ARTIST_MBID, "Portishead"))
        .with_release_groups(
            &mbid(ARTIST_MBID),
            vec![AlbumMetadata {
                mb_id: mbid(RG_MBID),
                title: "OK Computer".to_owned(),
                release_type: ReleaseType::Album,
                first_release: PartialDate::parse("1997"),
                genres: Vec::new(),
            }],
        )
        .with_tracks(
            &mbid(RG_MBID),
            vec![TrackMetadata {
                mb_id: None,
                disc_number: 1,
                track_number: 1,
                title: "Airbag".to_owned(),
                artist_credit: "Radiohead".to_owned(),
                duration_ms: Some(284_000),
            }],
        )
}

#[tokio::test]
async fn get_artist_returns_the_seeded_record() {
    let artist = provider()
        .get_artist_by_mbid(&mbid(ARTIST_MBID))
        .await
        .expect("get");
    assert_eq!("Radiohead", artist.name);
}

#[tokio::test]
async fn get_artist_unknown_mbid_is_not_found() {
    let err = provider()
        .get_artist_by_mbid(&mbid("00000000-0000-4000-8000-000000000000"))
        .await
        .expect_err("unknown id");
    assert!(matches!(err, MetadataError::NotFound));
}

#[tokio::test]
async fn search_filters_by_name_substring() {
    let results = provider().search_artist("head").await.expect("search");
    // Both "Radiohead" and "Portishead" contain "head".
    assert_eq!(2, results.len());
    let radiohead = provider().search_artist("radio").await.expect("search");
    assert_eq!(1, radiohead.len());
    assert_eq!("Radiohead", radiohead[0].name);
}

#[tokio::test]
async fn release_groups_and_tracks_resolve_by_mbid() {
    let albums = provider()
        .artist_release_groups(&mbid(ARTIST_MBID))
        .await
        .expect("release groups");
    assert_eq!(1, albums.len());
    assert_eq!("OK Computer", albums[0].title);

    let tracks = provider()
        .album_tracks(&mbid(RG_MBID))
        .await
        .expect("tracks");
    assert_eq!(1, tracks.len());
    assert_eq!("Airbag", tracks[0].title);
}

#[tokio::test]
async fn a_seeded_tracklist_is_one_edition_named_by_its_release_group() {
    let editions = provider()
        .release_group_editions(&mbid(RG_MBID))
        .await
        .expect("editions");
    let unseeded = provider()
        .release_group_editions(&mbid(ARTIST_MBID))
        .await
        .expect("editions");
    let tracks = provider()
        .edition_tracks(&mbid(RG_MBID))
        .await
        .expect("tracks");
    assert_eq!(
        (
            Editions::new(vec![EditionSummary {
                id: mbid(RG_MBID),
                media_track_counts: vec![1],
            }]),
            None,
            vec!["Airbag".to_owned()],
        ),
        (
            editions,
            unseeded,
            tracks
                .into_iter()
                .map(|track| track.title)
                .collect::<Vec<_>>(),
        ),
        "the seeded one-track list is one edition under the release group's id; an \
             unseeded group lists none",
    );
}

#[tokio::test]
async fn a_release_group_resolves_by_its_own_mbid() {
    let lookup = provider()
        .release_group(&mbid(RG_MBID))
        .await
        .expect("release group");
    assert_eq!(
        ReleaseGroupLookup {
            album: AlbumMetadata {
                mb_id: mbid(RG_MBID),
                title: "OK Computer".to_owned(),
                release_type: ReleaseType::Album,
                first_release: PartialDate::parse("1997"),
                genres: Vec::new(),
            },
            listed_for: vec![mbid(ARTIST_MBID)],
        },
        lookup,
        "the seeded release group resolves by its own id, listed for the artist holding it",
    );
}

#[tokio::test]
async fn a_left_out_release_group_is_credited_and_listed_for_no_artist() {
    let bootleg = AlbumMetadata {
        mb_id: mbid(OTHER_ARTIST_MBID),
        title: "Live in Praha".to_owned(),
        release_type: ReleaseType::Live,
        first_release: PartialDate::parse("2009"),
        genres: Vec::new(),
    };
    let provider = provider().with_left_out_release_group(&mbid(ARTIST_MBID), bootleg.clone());
    let expected = ReleaseGroupLookup {
        album: bootleg.clone(),
        listed_for: Vec::new(),
    };

    let credited = provider
        .credited_release_group(&mbid(ARTIST_MBID), &bootleg.mb_id)
        .await
        .expect("lookup");
    let by_id = provider
        .release_group(&bootleg.mb_id)
        .await
        .expect("lookup");
    let listed = provider
        .artist_release_groups(&mbid(ARTIST_MBID))
        .await
        .expect("release groups");

    assert_eq!(
        (Some(expected.clone()), expected, false),
        (credited, by_id, listed.contains(&bootleg)),
        "both lookups answer the group, and the artist's list does not hold it",
    );
}

#[tokio::test]
async fn release_group_unknown_mbid_is_not_found() {
    let err = provider()
        .release_group(&mbid("00000000-0000-4000-8000-000000000000"))
        .await
        .expect_err("unknown id");
    assert!(
        matches!(err, MetadataError::NotFound),
        "an unseeded release-group id is NotFound, got {err:?}",
    );
}

#[tokio::test]
async fn a_credited_lookup_answers_a_group_seeded_for_the_artist_alone() {
    let provider = provider();
    let credited = provider
        .credited_release_group(&mbid(ARTIST_MBID), &mbid(RG_MBID))
        .await
        .expect("lookup");
    let crediting_others = provider
        .credited_release_group(&mbid(OTHER_ARTIST_MBID), &mbid(RG_MBID))
        .await
        .expect("lookup");
    let unknown = provider
        .credited_release_group(
            &mbid(ARTIST_MBID),
            &mbid("00000000-0000-4000-8000-000000000000"),
        )
        .await;
    assert_eq!(
        (true, None, true),
        (
            credited.is_some(),
            crediting_others,
            matches!(unknown, Err(MetadataError::NotFound))
        ),
        "a group seeded for the artist answers, one seeded for another artist is None, \
             and an unseeded id is NotFound",
    );
}

#[tokio::test]
async fn unseeded_children_are_empty_not_an_error() {
    let albums = provider()
        .artist_release_groups(&mbid(OTHER_ARTIST_MBID))
        .await
        .expect("release groups");
    assert!(albums.is_empty());
}
#[tokio::test]
async fn seeded_hits_and_lookups_answer_in_place_of_the_derived_ones() {
    let other = AlbumMetadata {
        mb_id: mbid(RG_MBID),
        title: "OK Computer OKNOTOK".to_owned(),
        release_type: ReleaseType::Album,
        first_release: PartialDate::parse("2017"),
        genres: Vec::new(),
    };
    let merged = mbid(OTHER_ARTIST_MBID);
    let provider = provider()
        .with_release_group_hits(Vec::new())
        .with_release_group(&merged, other.clone());
    assert_eq!(
        (true, other),
        (
            provider
                .search_release_group("ok computer")
                .await
                .expect("search")
                .is_empty(),
            provider.release_group(&merged).await.expect("lookup").album,
        ),
        "the seeded hits and lookup answer"
    );
}

#[tokio::test]
async fn seeded_listings_answer_and_unseeded_ones_are_not_found() {
    let listed = TrackMetadata {
        mb_id: None,
        disc_number: 1,
        track_number: 1,
        title: "Airbag".to_owned(),
        artist_credit: "Radiohead".to_owned(),
        duration_ms: Some(285_000),
    };
    let provider = provider()
        .with_release_group_listings(&mbid(RG_MBID), vec![listed.clone()])
        .with_recording_listed_lengths(&mbid(ARTIST_MBID), vec![284_000, 290_000])
        .with_recording_credit(&mbid(ARTIST_MBID), Some("Radiohead"));
    assert_eq!(
        (
            vec![listed],
            vec![284_000, 290_000],
            Some("Radiohead".to_owned())
        ),
        (
            provider
                .release_group_listings(&mbid(RG_MBID))
                .await
                .expect("seeded listings"),
            provider
                .recording_listed_lengths(&mbid(ARTIST_MBID))
                .await
                .expect("seeded lengths"),
            provider
                .recording_credit(&mbid(ARTIST_MBID))
                .await
                .expect("the seeded credit"),
        ),
        "the seeded listings answer",
    );
    let unseeded = (
        provider
            .release_group_listings(&mbid(OTHER_ARTIST_MBID))
            .await,
        provider
            .recording_listed_lengths(&mbid(OTHER_ARTIST_MBID))
            .await,
        provider.recording_credit(&mbid(OTHER_ARTIST_MBID)).await,
    );
    assert!(
        matches!(
            unseeded,
            (
                Err(MetadataError::NotFound),
                Err(MetadataError::NotFound),
                Err(MetadataError::NotFound)
            )
        ),
        "a group or recording the provider does not know is not found: {unseeded:?}",
    );
}

#[tokio::test]
async fn a_scripted_failure_answers_every_call_of_its_method_and_is_counted() {
    let provider = provider().failing(MusicCall::AlbumTracks, FakeFailure::NotFound);
    let handle = provider.clone();
    let err = provider
        .album_tracks(&mbid(RG_MBID))
        .await
        .expect_err("scripted failure");
    assert!(matches!(err, MetadataError::NotFound), "got {err:?}");
    assert!(
        provider
            .edition_tracks(&mbid(RG_MBID))
            .await
            .is_ok_and(|tracks| tracks.len() == 1),
        "another method still answers"
    );
    assert_eq!(
        (1, 1),
        (
            handle.calls(MusicCall::AlbumTracks),
            handle.calls(MusicCall::EditionTracks)
        ),
        "each method's calls are counted"
    );
}
