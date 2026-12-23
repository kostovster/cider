use cider_api::music_routes::port::{AddArtist, ArtistLibrary as _};
use cider_core::MbId;
use cider_storage::Storage;
use cider_storage::test_util::at;

use super::{ENRICH_QID, EnrichOutcome, enrichment_fake, full_enrichment, provider_with_qid};
use crate::music::MusicCollaborators;
use crate::music::test::{
    ARTIST_MBID, collaborators_with, quiet_bus, seeded_storage, standard_profile,
};

// The QID makes the add path enrich; the discography is not under test here.
fn enriched_add_request(
    storage: &Storage,
    root_id: i64,
    quality_id: i64,
    metadata_profile_id: i64,
    outcome: EnrichOutcome,
) -> (MusicCollaborators, AddArtist) {
    let (bus, _disp) = quiet_bus();
    let collaborators = collaborators_with(
        storage,
        provider_with_qid(Some(ENRICH_QID)),
        bus,
        cider_search::AdapterCache::default(),
    )
    .with_enrichment(Box::new(enrichment_fake(outcome)));
    let request = AddArtist {
        mb_id: MbId::try_from(ARTIST_MBID).expect("mbid"),
        root_folder_id: root_id,
        quality_profile_id: quality_id,
        metadata_profile_id,
        monitored: true,
        release_group: None,
    };
    (collaborators, request)
}

// Add-time enrichment success: the resolved image/bio is persisted and the
// artist's metadata_checked_at is stamped (it clears the candidate gate).
#[tokio::test]
async fn add_persists_enrichment_on_success() {
    let (storage, root_id, quality_id, _dir) = seeded_storage().await;
    let profile_id = standard_profile(&storage).await;
    let (collaborators, request) = enriched_add_request(
        &storage,
        root_id,
        quality_id,
        profile_id,
        EnrichOutcome::Data(full_enrichment()),
    );

    let artist = collaborators.add(&request, at(5_000)).await.expect("add");

    let stored = storage
        .artists()
        .by_id(artist.id)
        .await
        .expect("query")
        .expect("artist");
    assert_eq!(full_enrichment().image_url, stored.image_url);
    assert_eq!(full_enrichment().bio, stored.bio);
    assert_eq!(full_enrichment().bio_source_url, stored.bio_source_url);
    let candidate = storage
        .artists()
        .list_needing_enrichment()
        .await
        .expect("candidates")
        .into_iter()
        .any(|c| c.id == artist.id);
    assert!(
        !candidate,
        "a stamped artist is not an enrichment candidate"
    );
    storage.close().await;
}

// Add-time absence: a completed lookup with no data still stamps, so the
// artist is not retried, and the columns stay NULL.
#[tokio::test]
async fn add_stamps_absence_when_enrichment_finds_nothing() {
    let (storage, root_id, quality_id, _dir) = seeded_storage().await;
    let profile_id = standard_profile(&storage).await;
    let (collaborators, request) = enriched_add_request(
        &storage,
        root_id,
        quality_id,
        profile_id,
        EnrichOutcome::Absent,
    );

    let artist = collaborators.add(&request, at(5_000)).await.expect("add");

    let stored = storage
        .artists()
        .by_id(artist.id)
        .await
        .expect("query")
        .expect("artist");
    assert_eq!(None, stored.image_url);
    assert_eq!(None, stored.bio);
    let candidate = storage
        .artists()
        .list_needing_enrichment()
        .await
        .expect("candidates")
        .into_iter()
        .any(|c| c.id == artist.id);
    assert!(!candidate, "an absence stamp clears the candidate gate");
    storage.close().await;
}

// Add-time transport error: the artist is still created, its enrichment
// columns stay NULL, and it remains an enrichment candidate (a later refresh
// retries). Enrichment never fails the add.
#[tokio::test]
async fn add_survives_enrichment_transport_error() {
    let (storage, root_id, quality_id, _dir) = seeded_storage().await;
    let profile_id = standard_profile(&storage).await;
    let (collaborators, request) = enriched_add_request(
        &storage,
        root_id,
        quality_id,
        profile_id,
        EnrichOutcome::Transport,
    );

    let artist = collaborators
        .add(&request, at(5_000))
        .await
        .expect("add still succeeds despite an enrichment transport error");

    let stored = storage
        .artists()
        .by_id(artist.id)
        .await
        .expect("query")
        .expect("artist");
    assert_eq!(
        None, stored.image_url,
        "nothing persisted on transport error"
    );
    let candidate = storage
        .artists()
        .list_needing_enrichment()
        .await
        .expect("candidates")
        .into_iter()
        .any(|c| c.id == artist.id);
    assert!(
        candidate,
        "a transport error leaves the artist a candidate to retry"
    );
    storage.close().await;
}
