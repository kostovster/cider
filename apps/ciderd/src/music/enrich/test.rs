use cider_core::{ArtistMetadata, MediaType};
use cider_events::{LibraryChange, LibraryChangeAction, NoopLibraryPublisher};
use cider_metadata::wikimedia::ArtistEnrichment;
use cider_storage::repo::ArtistEnrichment as StoredEnrichment;
use cider_storage::test_util::{TestStorage, at, storage};
use cider_test_support::{FakeEnrichmentSource, FakeFailure, FakeMusicMetadataProvider};

use super::enrich_once;
use crate::library_publisher::test::RecordingLibrary;
use crate::music::refresh::test::{mbid, seed_candidates, seed_one_artist};
use crate::music::test::ARTIST_MBID;

mod added;

const ENRICH_QID: &str = "Q11649";

enum EnrichOutcome {
    Data(ArtistEnrichment),
    Absent,
    // A transport failure (the caller must not stamp).
    Transport,
}

fn enrichment_fake(outcome: EnrichOutcome) -> FakeEnrichmentSource {
    match outcome {
        EnrichOutcome::Data(enrichment) => FakeEnrichmentSource::new().with_enrichment(enrichment),
        EnrichOutcome::Absent => FakeEnrichmentSource::new(),
        EnrichOutcome::Transport => FakeEnrichmentSource::new().failing(FakeFailure::RateLimited),
    }
}

fn provider_with_qid(qid: Option<&str>) -> FakeMusicMetadataProvider {
    FakeMusicMetadataProvider::new().with_artist(ArtistMetadata {
        mb_id: mbid(ARTIST_MBID),
        name: "Pink Floyd".to_owned(),
        sort_name: Some("Pink Floyd".to_owned()),
        disambiguation: None,
        country: Some("GB".to_owned()),
        genres: Vec::new(),
        wikidata_qid: qid.map(str::to_owned),
    })
}

fn full_enrichment() -> ArtistEnrichment {
    ArtistEnrichment {
        image_url: Some(
            "https://commons.wikimedia.org/wiki/Special:FilePath/x.png?width=344".to_owned(),
        ),
        bio: Some("An English rock band.".to_owned()),
        bio_source_url: Some("https://en.wikipedia.org/wiki/Pink_Floyd".to_owned()),
    }
}

fn provider_with_qids(mbids: &[&str], qid: &str) -> FakeMusicMetadataProvider {
    let mut provider = FakeMusicMetadataProvider::new();
    for mb in mbids {
        provider = provider.with_artist(ArtistMetadata {
            mb_id: mbid(mb),
            name: "Artist".to_owned(),
            sort_name: Some("Artist".to_owned()),
            disambiguation: None,
            country: None,
            genres: Vec::new(),
            wikidata_qid: Some(qid.to_owned()),
        });
    }
    provider
}

// Enrichment success: a never-checked artist with a Wikidata QID gets its
// image/bio persisted and its metadata_checked_at stamped, so it clears the
// candidate gate.
#[tokio::test]
async fn enrich_once_persists_and_stamps_a_candidate() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let id = seed_one_artist(&storage).await;
    let provider = provider_with_qid(Some(ENRICH_QID));
    let enrichment = enrichment_fake(EnrichOutcome::Data(full_enrichment()));
    let library = RecordingLibrary::default();

    let metrics = enrich_once(&storage, &provider, &enrichment, &library, at(9_000)).await;

    assert_eq!(
        vec![LibraryChange::new(
            MediaType::Music,
            LibraryChangeAction::Changed,
            id
        )],
        library.told(),
        "the artist's open page is told",
    );
    assert_eq!(1, metrics.enriched, "the candidate resolved image/bio");
    assert_eq!(0, metrics.absent);
    assert_eq!(0, metrics.enrich_errored);

    let artist = storage
        .artists()
        .by_id(id)
        .await
        .expect("query")
        .expect("artist");
    assert_eq!(full_enrichment().image_url, artist.image_url);
    assert_eq!(full_enrichment().bio, artist.bio);
    assert_eq!(full_enrichment().bio_source_url, artist.bio_source_url);

    let still_candidate = storage
        .artists()
        .list_needing_enrichment()
        .await
        .expect("candidates")
        .into_iter()
        .any(|candidate| candidate.id == id);
    assert!(
        !still_candidate,
        "a stamped artist is no longer a candidate"
    );
}

// Enrichment absence: a completed lookup with no data still stamps, so the
// artist is not retried forever, and its columns stay NULL.
#[tokio::test]
async fn enrich_once_absence_stamps_without_data() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let id = seed_one_artist(&storage).await;
    let provider = provider_with_qid(Some(ENRICH_QID));
    let enrichment = enrichment_fake(EnrichOutcome::Absent);

    let metrics = enrich_once(
        &storage,
        &provider,
        &enrichment,
        &NoopLibraryPublisher,
        at(9_000),
    )
    .await;

    assert_eq!(1, metrics.absent, "the lookup completed with no data");
    assert_eq!(0, metrics.enriched);
    assert_eq!(0, metrics.enrich_errored);

    let artist = storage
        .artists()
        .by_id(id)
        .await
        .expect("query")
        .expect("artist");
    assert_eq!(None, artist.image_url);
    assert_eq!(None, artist.bio);
    let still_candidate = storage
        .artists()
        .list_needing_enrichment()
        .await
        .expect("candidates")
        .into_iter()
        .any(|candidate| candidate.id == id);
    assert!(!still_candidate, "an absence stamp clears the gate too");
}

// Enrichment transport error: nothing is stamped, so the artist stays a
// candidate and is retried a later tick.
#[tokio::test]
async fn enrich_once_transport_error_leaves_candidate() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let id = seed_one_artist(&storage).await;
    let provider = provider_with_qid(Some(ENRICH_QID));
    let enrichment = enrichment_fake(EnrichOutcome::Transport);

    let metrics = enrich_once(
        &storage,
        &provider,
        &enrichment,
        &NoopLibraryPublisher,
        at(9_000),
    )
    .await;

    assert_eq!(1, metrics.enrich_errored, "a transport error is counted");
    assert_eq!(0, metrics.enriched);
    assert_eq!(0, metrics.absent);

    let artist = storage
        .artists()
        .by_id(id)
        .await
        .expect("query")
        .expect("artist");
    assert_eq!(
        None, artist.image_url,
        "nothing persisted on transport error"
    );
    let still_candidate = storage
        .artists()
        .list_needing_enrichment()
        .await
        .expect("candidates")
        .into_iter()
        .any(|candidate| candidate.id == id);
    assert!(
        still_candidate,
        "a transport error leaves the artist a candidate"
    );
}

// An artist with no Wikidata relation resolves to absence (stamped), never an
// error — the enrichment source is never even called.
#[tokio::test]
async fn enrich_once_no_qid_is_absence() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let id = seed_one_artist(&storage).await;
    let provider = provider_with_qid(None);
    let enrichment = enrichment_fake(EnrichOutcome::Transport);

    let metrics = enrich_once(
        &storage,
        &provider,
        &enrichment,
        &NoopLibraryPublisher,
        at(9_000),
    )
    .await;

    assert_eq!(1, metrics.absent, "no Wikidata relation is an absence");
    assert_eq!(0, metrics.enrich_errored);
    let still_candidate = storage
        .artists()
        .list_needing_enrichment()
        .await
        .expect("candidates")
        .into_iter()
        .any(|candidate| candidate.id == id);
    assert!(!still_candidate, "the absence stamp clears the gate");
}

// Skip-when-stamped: a pre-stamped artist is not a candidate, so a second
// enrichment pass never re-processes it — only the unstamped peer is.
#[tokio::test]
async fn enrich_once_skips_already_stamped() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let id = seed_one_artist(&storage).await;
    // Pre-stamp the artist (as a prior successful pass would).
    storage
        .artists()
        .record_enrichment(id, &StoredEnrichment::default(), at(1_000))
        .await
        .expect("pre-stamp");
    let provider = provider_with_qid(Some(ENRICH_QID));
    let enrichment = enrichment_fake(EnrichOutcome::Data(full_enrichment()));

    let metrics = enrich_once(
        &storage,
        &provider,
        &enrichment,
        &NoopLibraryPublisher,
        at(9_000),
    )
    .await;

    assert_eq!(0, metrics.enriched, "the stamped artist is not reprocessed");
    assert_eq!(0, metrics.absent);
    assert_eq!(0, metrics.enrich_errored);
    let artist = storage
        .artists()
        .by_id(id)
        .await
        .expect("query")
        .expect("artist");
    assert_eq!(None, artist.image_url, "the stamped artist keeps its NULLs");
}

// The emitted tick metrics aggregate across every candidate in the pass —
// the counts the INFO progress/summary lines report are the sum over the
// whole sweep, not a single artist. Pins that a multi-artist tick surfaces
// the true totals an operator watches.
#[tokio::test]
async fn enrich_once_aggregates_counts_across_candidates() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let mbids = [
        "83d91898-7763-47d7-b03b-b92132375c47",
        "a74b1b7f-71a5-4011-9441-d0b5e4122711",
        "b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d",
    ];
    seed_candidates(&storage, &mbids).await;
    let provider = provider_with_qids(&mbids, ENRICH_QID);
    let enrichment = enrichment_fake(EnrichOutcome::Data(full_enrichment()));

    let metrics = enrich_once(
        &storage,
        &provider,
        &enrichment,
        &NoopLibraryPublisher,
        at(9_000),
    )
    .await;

    assert_eq!(
        3, metrics.enriched,
        "all three candidates aggregate into the emitted enriched count",
    );
    assert_eq!(0, metrics.absent);
    assert_eq!(0, metrics.enrich_errored);
    assert_eq!(
        0,
        storage
            .artists()
            .list_needing_enrichment()
            .await
            .expect("candidates")
            .len(),
        "every candidate was stamped, clearing the gate",
    );
}
