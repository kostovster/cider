#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::sync::atomic::{AtomicUsize, Ordering};

use cider_core::{MbId, MediaType, QualityTier};
use cider_storage::Storage;
use cider_storage::repo::{ArtistEnrichment, NewArtist};
use cider_storage::test_util::{self, Placement, TestStorage, at, storage};

fn mbid(s: &str) -> MbId {
    MbId::try_from(s).expect("valid mbid")
}

// Each call mints a unique root path + quality name so seeding several artists in one test does not collide on the `root_folders.path` / quality-name uniqueness.
async fn fixtures(storage: &Storage) -> (Placement, i64) {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let placement = Placement::seed(
        storage,
        &format!("/data/music/{seq}"),
        test_util::quality_profile(
            &format!("Lossless {seq}"),
            MediaType::Music,
            &[QualityTier::Flac],
            QualityTier::Flac,
        ),
    )
    .await;
    let metadata = storage
        .metadata_profiles()
        .list()
        .await
        .expect("metadata profiles")
        .first()
        .expect("a seeded metadata profile")
        .id;
    (placement, metadata)
}

async fn seed_artist(storage: &Storage, mb: &str, name: &str) -> i64 {
    let (placement, metadata) = fixtures(storage).await;
    storage
        .artists()
        .create(&NewArtist {
            mb_id: Some(mbid(mb)),
            added_at: at(2_000),
            ..test_util::new_artist(name, placement, metadata)
        })
        .await
        .expect("create artist")
        .id
}

const A_MBID: &str = "a74b1b7f-71a5-4011-9441-d0b5e4122711";
const B_MBID: &str = "b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d";

#[tokio::test]
async fn a_new_artist_has_no_enrichment_fields() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let id = seed_artist(&storage, A_MBID, "Radiohead").await;

    let artist = storage
        .artists()
        .by_id(id)
        .await
        .expect("query")
        .expect("artist exists");

    assert_eq!(None, artist.image_url);
    assert_eq!(None, artist.bio);
    assert_eq!(None, artist.bio_source_url);
}

#[tokio::test]
async fn record_enrichment_persists_the_three_fields() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let id = seed_artist(&storage, A_MBID, "Radiohead").await;

    let enrichment = ArtistEnrichment {
        image_url: Some(
            "https://commons.wikimedia.org/wiki/Special:FilePath/x.png?width=640".to_owned(),
        ),
        bio: Some("An English rock band.".to_owned()),
        bio_source_url: Some("https://en.wikipedia.org/wiki/Radiohead".to_owned()),
    };
    storage
        .artists()
        .record_enrichment(id, &enrichment, at(9_000))
        .await
        .expect("record enrichment");

    let artist = storage
        .artists()
        .by_id(id)
        .await
        .expect("query")
        .expect("artist exists");
    assert_eq!(enrichment.image_url, artist.image_url);
    assert_eq!(enrichment.bio, artist.bio);
    assert_eq!(enrichment.bio_source_url, artist.bio_source_url);
}

#[tokio::test]
async fn absence_enrichment_persists_nulls() {
    // The ABSENCE outcome writes NULLs for all three fields (and still stamps
    // metadata_checked_at — see the gate test); the row's fields stay None.
    let TestStorage { storage, dir: _dir } = storage().await;
    let id = seed_artist(&storage, A_MBID, "Obscure Artist").await;

    storage
        .artists()
        .record_enrichment(id, &ArtistEnrichment::default(), at(9_000))
        .await
        .expect("record absence");

    let artist = storage
        .artists()
        .by_id(id)
        .await
        .expect("query")
        .expect("artist exists");
    assert_eq!(None, artist.image_url);
    assert_eq!(None, artist.bio);
    assert_eq!(None, artist.bio_source_url);
}

#[tokio::test]
async fn recording_enrichment_clears_the_candidate_gate() {
    // Stamping metadata_checked_at (on success) removes the artist from the
    // fill-if-null candidate set — absence never retries; an unstamped peer
    // (a transport error, or simply not yet processed) stays a candidate.
    let TestStorage { storage, dir: _dir } = storage().await;
    let enriched = seed_artist(&storage, A_MBID, "Radiohead").await;
    let untouched = seed_artist(&storage, B_MBID, "Portishead").await;

    storage
        .artists()
        .record_enrichment(
            enriched,
            &ArtistEnrichment {
                image_url: Some(
                    "https://commons.wikimedia.org/wiki/Special:FilePath/x.png?width=640"
                        .to_owned(),
                ),
                bio: None,
                bio_source_url: None,
            },
            at(9_000),
        )
        .await
        .expect("record enrichment");

    let candidate_ids: Vec<i64> = storage
        .artists()
        .list_needing_enrichment()
        .await
        .expect("candidates")
        .into_iter()
        .map(|artist| artist.id)
        .collect();

    assert!(
        !candidate_ids.contains(&enriched),
        "a stamped artist is no longer a candidate (absence never retries)",
    );
    assert!(
        candidate_ids.contains(&untouched),
        "an unstamped artist stays a candidate (transport error retries)",
    );
}

#[tokio::test]
async fn an_absence_stamp_also_clears_the_gate() {
    // Even an all-NULL absence write stamps metadata_checked_at, so an artist
    // Wikidata/Commons knows nothing about is not retried forever.
    let TestStorage { storage, dir: _dir } = storage().await;
    let id = seed_artist(&storage, A_MBID, "Obscure Artist").await;

    storage
        .artists()
        .record_enrichment(id, &ArtistEnrichment::default(), at(9_000))
        .await
        .expect("record absence");

    let still_candidate = storage
        .artists()
        .list_needing_enrichment()
        .await
        .expect("candidates")
        .into_iter()
        .any(|artist| artist.id == id);
    assert!(
        !still_candidate,
        "an absence stamp clears the candidate gate too",
    );
}
