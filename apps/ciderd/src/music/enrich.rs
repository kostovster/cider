//! Artist enrichment: an artist's picture and biography from Wikimedia, fetched
//! as the artist is added and, for every artist not yet checked, by the track
//! refresh loop.

use jiff::Timestamp;

use cider_core::Artist;
use cider_events::LibraryPublisher;
use cider_metadata::wikimedia::ArtistEnrichmentSource;
use cider_metadata::{MetadataError, MusicMetadataProviderCore};
use cider_storage::Storage;
use cider_storage::repo::ArtistEnrichment as StoredEnrichment;

use super::MusicCollaborators;
use super::refresh::{self, TickMetrics};

// Small enough that a systematic failure surfaces within a minute of MusicBrainz-paced work, large enough not to flood the logs.
const ENRICH_LOG_EVERY: usize = 25;

impl MusicCollaborators {
    // A transport error leaves the four columns NULL and unstamped so the refresh pass retries.
    pub(super) async fn enrich_artist(
        &self,
        artist_id: i64,
        wikidata_qid: Option<&str>,
        now: Timestamp,
    ) {
        let (Some(source), Some(qid)) = (self.enrichment(), wikidata_qid) else {
            return;
        };
        match source.fetch_artist(qid).await {
            Ok(enrichment) => {
                let record = to_storage_enrichment(enrichment);
                if let Err(err) = self
                    .storage
                    .artists()
                    .record_enrichment(artist_id, &record, now)
                    .await
                {
                    tracing::warn!(artist_id, error = %err, "add-artist could not persist enrichment");
                }
            }
            Err(err) => {
                tracing::warn!(
                    artist_id,
                    error = %err,
                    "add-artist enrichment hit a transport error; leaving unstamped for a later refresh retry",
                );
            }
        }
    }
}

/// One enrichment tick over the never-checked artists (`metadata_checked_at IS
/// NULL`), returning the per-tick metrics (also logged). A stamped
/// artist — success or absence — never reappears; a transport error is counted
/// and the artist is left for a later tick.
pub(super) async fn enrich_once(
    storage: &Storage,
    metadata: &dyn MusicMetadataProviderCore,
    enrichment: &dyn ArtistEnrichmentSource,
    library: &dyn LibraryPublisher,
    now: Timestamp,
) -> TickMetrics {
    let candidates = match storage.artists().list_needing_enrichment().await {
        Ok(artists) => artists,
        Err(err) => {
            tracing::warn!(error = %err, "music enrichment could not list candidates");
            return TickMetrics::default();
        }
    };

    let pending = candidates.len();
    let mut metrics = TickMetrics::default();
    for (index, artist) in candidates.iter().enumerate() {
        let enriched = enrich_artist(storage, metadata, enrichment, artist, now).await;
        if 0 < enriched.enriched {
            refresh::tell(library, artist.id);
        }
        metrics.merge(enriched);
        // Emit running counts during the sweep, not only at the end: a first-run
        // pass over a full library is serial at MusicBrainz's 1 req/sec, so the
        // end-of-pass summary can be 15+ minutes away. A systematic failure (e.g.
        // a Wikimedia 403 storm — every fetch errors, nothing stamps, `errored`
        // climbs while `pending` never shrinks) is then visible in the logs within
        // seconds rather than requiring a DB query.
        if (index + 1) % ENRICH_LOG_EVERY == 0 {
            tracing::info!(
                pending,
                processed = index + 1,
                enriched = metrics.enriched,
                absent = metrics.absent,
                errored = metrics.enrich_errored,
                "music enrichment progress",
            );
        }
    }

    // Skip the summary line when the library has nothing to enrich, so the
    // steady state does not log an all-zero line every tick (the track-refresh
    // tick line already confirms the loop is alive).
    if pending > 0 {
        tracing::info!(
            pending,
            enriched = metrics.enriched,
            absent = metrics.absent,
            errored = metrics.enrich_errored,
            "music enrichment tick complete",
        );
    }
    metrics
}

// A completed lookup is stamped so it never recurs; a transport error is counted and left unstamped for a later tick.
async fn enrich_artist(
    storage: &Storage,
    metadata: &dyn MusicMetadataProviderCore,
    enrichment: &dyn ArtistEnrichmentSource,
    artist: &Artist,
    now: Timestamp,
) -> TickMetrics {
    // No MBID → the QID can never be resolved; stamp absence so the artist stops
    // recurring rather than being re-listed every tick forever.
    let Some(mb_id) = artist.mb_id.clone() else {
        return stamp_absence(storage, artist.id, now).await;
    };
    let wikidata_qid = match metadata.get_artist_by_mbid(&mb_id).await {
        Ok(meta) => meta.wikidata_qid,
        // An unknown MBID is terminal (it will not gain a record): treat as
        // absence and stamp.
        Err(MetadataError::NotFound) => None,
        Err(err) => {
            tracing::warn!(artist_id = artist.id, error = %err, "music enrichment MusicBrainz lookup failed; retrying next tick");
            return TickMetrics {
                enrich_errored: 1,
                ..TickMetrics::default()
            };
        }
    };
    let Some(qid) = wikidata_qid else {
        return stamp_absence(storage, artist.id, now).await;
    };

    match enrichment.fetch_artist(&qid).await {
        Ok(result) => {
            let has_data = result.image_url.is_some()
                || result.bio.is_some()
                || result.bio_source_url.is_some();
            let record = to_storage_enrichment(result);
            if let Err(err) = storage
                .artists()
                .record_enrichment(artist.id, &record, now)
                .await
            {
                tracing::warn!(artist_id = artist.id, error = %err, "music enrichment could not persist result");
                return TickMetrics {
                    enrich_errored: 1,
                    ..TickMetrics::default()
                };
            }
            if has_data {
                TickMetrics {
                    enriched: 1,
                    ..TickMetrics::default()
                }
            } else {
                TickMetrics {
                    absent: 1,
                    ..TickMetrics::default()
                }
            }
        }
        Err(err) => {
            tracing::warn!(artist_id = artist.id, error = %err, "music enrichment Wikimedia transport error; retrying next tick");
            TickMetrics {
                enrich_errored: 1,
                ..TickMetrics::default()
            }
        }
    }
}

// A persist failure is counted as a transport error (the artist stays a candidate and retries).
async fn stamp_absence(storage: &Storage, artist_id: i64, now: Timestamp) -> TickMetrics {
    match storage
        .artists()
        .record_enrichment(artist_id, &StoredEnrichment::default(), now)
        .await
    {
        Ok(()) => TickMetrics {
            absent: 1,
            ..TickMetrics::default()
        },
        Err(err) => {
            tracing::warn!(artist_id, error = %err, "music enrichment could not stamp absence");
            TickMetrics {
                enrich_errored: 1,
                ..TickMetrics::default()
            }
        }
    }
}

// Fully qualified to disambiguate the two identically named `ArtistEnrichment` types.
fn to_storage_enrichment(
    enrichment: cider_metadata::wikimedia::ArtistEnrichment,
) -> cider_storage::repo::ArtistEnrichment {
    cider_storage::repo::ArtistEnrichment {
        image_url: enrichment.image_url,
        bio: enrichment.bio,
        bio_source_url: enrichment.bio_source_url,
    }
}

#[cfg(test)]
mod test;
