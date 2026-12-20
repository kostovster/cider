//! A configurable [`ArtistEnrichmentSource`].
//!
//! Every QID answers the seeded [`ArtistEnrichment`] (by default every field
//! `None`, a completed lookup that found nothing); a lookup can fail by script,
//! be counted and be preceded by a hook.

use async_trait::async_trait;

use cider_metadata::MetadataError;
use cider_metadata::wikimedia::{ArtistEnrichment, ArtistEnrichmentSource};

use crate::fake_script::{BeforeCall, FakeFailure, Script};

/// The [`ArtistEnrichmentSource`] method, as a script or a count names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EnrichmentCall {
    Artist,
}

#[derive(Clone, Default)]
pub struct FakeEnrichmentSource {
    enrichment: ArtistEnrichment,
    script: Script<EnrichmentCall>,
}

impl FakeEnrichmentSource {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Answer every QID with `enrichment`.
    #[must_use]
    pub fn with_enrichment(mut self, enrichment: ArtistEnrichment) -> Self {
        self.enrichment = enrichment;
        self
    }

    /// Answer every lookup with `failure`.
    #[must_use]
    pub fn failing(mut self, failure: FakeFailure) -> Self {
        self.script.fail(EnrichmentCall::Artist, failure);
        self
    }

    /// Await `hook` before answering each lookup.
    #[must_use]
    pub fn before_each_call(mut self, hook: BeforeCall<EnrichmentCall>) -> Self {
        self.script.run_before_each_call(hook);
        self
    }

    /// How many lookups were made.
    #[must_use]
    pub fn calls(&self) -> usize {
        self.script.calls(EnrichmentCall::Artist)
    }
}

#[async_trait]
impl ArtistEnrichmentSource for FakeEnrichmentSource {
    async fn fetch_artist(&self, _qid: &str) -> Result<ArtistEnrichment, MetadataError> {
        self.script.enter(EnrichmentCall::Artist).await?;
        Ok(self.enrichment.clone())
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use cider_metadata::MetadataError;
    use cider_metadata::wikimedia::{ArtistEnrichment, ArtistEnrichmentSource};

    use super::FakeEnrichmentSource;
    use crate::fake_script::FakeFailure;

    fn enrichment() -> ArtistEnrichment {
        ArtistEnrichment {
            image_url: Some("https://commons.example/radiohead.png".to_owned()),
            bio: Some("An English rock band.".to_owned()),
            bio_source_url: Some("https://en.wikipedia.org/wiki/Radiohead".to_owned()),
        }
    }

    #[tokio::test]
    async fn every_qid_answers_the_seeded_enrichment() {
        let source = FakeEnrichmentSource::new().with_enrichment(enrichment());
        assert_eq!(
            enrichment(),
            source.fetch_artist("Q11649").await.expect("lookup"),
            "the seeded enrichment answers"
        );
        assert_eq!(1, source.calls(), "the lookup was counted");
    }

    #[tokio::test]
    async fn an_unseeded_source_answers_the_empty_enrichment() {
        let found = FakeEnrichmentSource::new()
            .fetch_artist("Q1")
            .await
            .expect("lookup");
        assert_eq!(
            ArtistEnrichment::default(),
            found,
            "an unseeded source answers no data"
        );
    }

    #[tokio::test]
    async fn a_scripted_failure_answers_every_lookup() {
        let err = FakeEnrichmentSource::new()
            .failing(FakeFailure::RateLimited)
            .fetch_artist("Q1")
            .await
            .expect_err("scripted failure");
        assert!(matches!(err, MetadataError::RateLimited), "got {err:?}");
    }
}
