//! Keyless artist image + biography enrichment via the Wikimedia projects.
//!
//! The image URL is *constructed*, never fetched. The biography
//! attribution URL is likewise constructed from the sitelink title
//! (`https://en.wikipedia.org/wiki/{title}`), never taken from the response.
//!
//! # The success / absence / transport-error trichotomy
//! [`WikimediaClient::fetch_artist`] carries the distinction in its `Result`:
//! `Ok` (even with every field `None`) means the lookup *completed* — the caller
//! stamps `metadata_checked_at` and never retries; `Err` means a transport / HTTP
//! failure — the caller leaves the columns NULL and retries a later cycle. A
//! disambiguation Wikipedia summary is an *absence* (no bio), not an error.

use std::collections::HashMap;
use std::num::NonZeroU32;
use std::time::Duration;

use async_trait::async_trait;
use cider_common::base_url::BaseUrl;
use cider_common::path;
use cider_http::client::{Builder, RedirectPolicy};
use cider_http::rate_limit::{BucketConfig, PerHostBucket};
use cider_http::retry::RetryPolicy;
use serde::Deserialize;

use crate::MetadataError;
use crate::provider_http::{self, Requester, Status, StatusTable};
use crate::util::clamp_overview;

const DEFAULT_WIKIDATA_BASE_URL: &str = "https://www.wikidata.org/";
const DEFAULT_WIKIPEDIA_BASE_URL: &str = "https://en.wikipedia.org/";
const DEFAULT_COMMONS_BASE_URL: &str = "https://commons.wikimedia.org/";

// The biography's source link always points at the real English Wikipedia, independent of the (test-overridable) fetch base URL.
const WIKIPEDIA_ARTICLE_PREFIX: &str = "https://en.wikipedia.org/wiki/";

// A small per-host bucket refilled each second keeps the keyless enrichment well within Wikimedia's fair-use guidance while letting a burst of retries proceed without a wall-clock wait.
const RATE_LIMIT_CAPACITY: NonZeroU32 = match NonZeroU32::new(8) {
    Some(cap) => cap,
    None => unreachable!(),
};
const RATE_LIMIT_REFILL: Duration = Duration::from_secs(1);

// Commons browser-thumbnail width in CSS pixels: the artist page draws the image
// at most 120 px across (`web` `DetailHeader` round art), so this stays crisp at 2×.
const THUMBNAIL_WIDTH: u32 = 344;

const WIKIDATA_API_PATH: [&str; 2] = ["w", "api.php"];
const WIKIPEDIA_SUMMARY_PATH: [&str; 4] = ["api", "rest_v1", "page", "summary"];
const COMMONS_FILEPATH_PATH: [&str; 2] = ["wiki", "Special:FilePath"];

const PARAM_ACTION: &str = "action";
const ACTION_WBGETENTITIES: &str = "wbgetentities";
const PARAM_IDS: &str = "ids";
const PARAM_PROPS: &str = "props";
const PROPS_CLAIMS_SITELINKS: &str = "claims|sitelinks";
const PARAM_LANGUAGES: &str = "languages";
const LANGUAGE_EN: &str = "en";
const PARAM_SITEFILTER: &str = "sitefilter";
const PARAM_FORMAT: &str = "format";
const FORMAT_JSON: &str = "json";
const PARAM_WIDTH: &str = "width";

const CLAIM_IMAGE: &str = "P18";
const SITELINK_ENWIKI: &str = "enwiki";
const SNAKTYPE_VALUE: &str = "value";
const SUMMARY_TYPE_DISAMBIGUATION: &str = "disambiguation";

const STATUSES: StatusTable = &[
    (404, Status::NotFound),
    (429, Status::RateLimited),
    (503, Status::RateLimited),
];

/// Static configuration for the Wikimedia enrichment client.
///
/// The Wikidata and Wikipedia base URLs are overridable; the Commons base URL
/// is always the real Commons host.
#[derive(Debug, Clone)]
pub struct WikimediaConfig {
    /// Descriptive User-Agent with a contact, sent on every request (Wikimedia's
    /// UA policy bans a generic UA). Validated non-empty at construction.
    user_agent: String,
    /// Base URL of the Wikidata action API.
    wikidata_base_url: BaseUrl,
    /// Base URL of the English Wikipedia REST API.
    wikipedia_base_url: BaseUrl,
    /// Base URL of Wikimedia Commons (the image URL is constructed against it;
    /// no request is issued there).
    commons_base_url: BaseUrl,
}

impl WikimediaConfig {
    /// Build a config from a User-Agent string, defaulting the three base URLs.
    ///
    /// # Errors
    /// Returns [`MetadataError::AuthFailed`] if the User-Agent is empty
    /// (Wikimedia rejects a request with no descriptive UA), or
    /// [`MetadataError::Other`] if a compiled-in default URL fails to parse (a
    /// build-time invariant).
    pub fn new(user_agent: String) -> Result<Self, MetadataError> {
        if user_agent.trim().is_empty() {
            return Err(MetadataError::AuthFailed {
                reason: "Wikimedia user_agent is empty".to_owned(),
            });
        }
        Ok(Self {
            user_agent,
            wikidata_base_url: BaseUrl::parse(DEFAULT_WIKIDATA_BASE_URL)
                .map_err(provider_http::into_other)?,
            wikipedia_base_url: BaseUrl::parse(DEFAULT_WIKIPEDIA_BASE_URL)
                .map_err(provider_http::into_other)?,
            commons_base_url: BaseUrl::parse(DEFAULT_COMMONS_BASE_URL)
                .map_err(provider_http::into_other)?,
        })
    }

    /// Override the Wikidata base URL.
    #[must_use]
    pub fn with_wikidata_base_url(mut self, base: BaseUrl) -> Self {
        self.wikidata_base_url = base;
        self
    }

    /// Override the Wikipedia base URL.
    #[must_use]
    pub fn with_wikipedia_base_url(mut self, base: BaseUrl) -> Self {
        self.wikipedia_base_url = base;
        self
    }
}

/// The enrichment record a Wikidata QID resolves to.
///
/// Every field is optional:
/// an all-`None` value is the genuine ABSENCE outcome (the caller stamps and
/// never retries), distinct from a transport error (an `Err` from
/// [`WikimediaClient::fetch_artist`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArtistEnrichment {
    /// A Commons `Special:FilePath` browser-thumbnail URL, when the entity has a
    /// `P18` image claim.
    pub image_url: Option<String>,
    /// The English-Wikipedia lead paragraph, clamped to the overview bound, when
    /// the entity has an enwiki sitelink whose summary is a real article.
    pub bio: Option<String>,
    /// The constructed Wikipedia attribution URL, present iff [`Self::bio`] is.
    pub bio_source_url: Option<String>,
}

/// An artist-enrichment source keyed by Wikidata QID. Object-safe so the
/// composition root can inject the real [`WikimediaClient`] and tests a fake.
#[async_trait]
pub trait ArtistEnrichmentSource: Send + Sync {
    /// Resolve `qid`'s image + biography enrichment.
    ///
    /// # Errors
    /// Returns [`MetadataError`] on a transport / HTTP failure. A completed
    /// lookup with no data is `Ok` with every field `None`, never an error.
    async fn fetch_artist(&self, qid: &str) -> Result<ArtistEnrichment, MetadataError>;
}

/// Wikimedia keyless enrichment client.
pub struct WikimediaClient {
    config: WikimediaConfig,
    http: Requester,
}

impl WikimediaClient {
    /// Construct a client from config.
    ///
    /// # Errors
    /// Returns [`MetadataError::Other`] if the HTTP client's TLS backend fails to
    /// initialise.
    pub fn create(config: WikimediaConfig) -> Result<Self, MetadataError> {
        Self::create_with_retry(config, DEFAULT_RETRY_POLICY)
    }

    /// Construct a client with an explicit retry policy.
    ///
    /// # Errors
    /// Returns [`MetadataError::Other`] if the HTTP client's TLS backend fails to
    /// initialise.
    pub fn create_with_retry(
        config: WikimediaConfig,
        retry_policy: RetryPolicy,
    ) -> Result<Self, MetadataError> {
        let limiter = PerHostBucket::new(BucketConfig {
            capacity: RATE_LIMIT_CAPACITY,
            refill_period: RATE_LIMIT_REFILL,
        });
        // Wikimedia bans a generic UA — thread the configured descriptive UA onto
        // the wire. `SameOriginOnly`: a cross-host redirect on these read
        // endpoints is a hostile/compromised response, so stopping it closes the
        // SSRF-reach edge (a `302 Location: http://169.254.169.254/...` cannot be
        // followed).
        Requester::build(
            Builder::new()
                .with_user_agent(config.user_agent.clone())
                .with_redirect_policy(RedirectPolicy::SameOriginOnly),
            limiter,
            retry_policy,
            STATUSES,
        )
        .map(|http| Self { config, http })
    }

    /// Resolve `qid`'s enrichment: read the Wikidata entity for its image claim
    /// and enwiki sitelink, then (when a sitelink exists) the Wikipedia summary
    /// for the biography.
    ///
    /// # Errors
    /// Returns [`MetadataError`] on a transport / HTTP failure of either lookup.
    pub async fn fetch_artist(&self, qid: &str) -> Result<ArtistEnrichment, MetadataError> {
        let entity = self.fetch_entity(qid).await?;
        let image_url = entity
            .image_filename()
            .map(|filename| self.commons_image_url(&filename));
        let (bio, bio_source_url) = match entity.enwiki_title() {
            Some(title) => self.fetch_bio(&title).await?,
            None => (None, None),
        };
        Ok(ArtistEnrichment {
            image_url,
            bio,
            bio_source_url,
        })
    }

    // An entity absent from the response is the absence outcome (an empty [`WikidataEntity`]), not an error.
    async fn fetch_entity(&self, qid: &str) -> Result<WikidataEntity, MetadataError> {
        let mut url = self.config.wikidata_base_url.endpoint(&WIKIDATA_API_PATH);
        {
            let mut pairs = url.query_pairs_mut();
            pairs.append_pair(PARAM_ACTION, ACTION_WBGETENTITIES);
            pairs.append_pair(PARAM_IDS, qid);
            pairs.append_pair(PARAM_PROPS, PROPS_CLAIMS_SITELINKS);
            pairs.append_pair(PARAM_LANGUAGES, LANGUAGE_EN);
            pairs.append_pair(PARAM_SITEFILTER, SITELINK_ENWIKI);
            pairs.append_pair(PARAM_FORMAT, FORMAT_JSON);
        }
        let value = self.http.get_json(&url).await?;
        let response: WikidataResponse = provider_http::decode(value, "wikidata entities")?;
        Ok(response
            .entities
            .into_iter()
            .find_map(|(id, entity)| (id == qid).then_some(entity))
            .unwrap_or_default())
    }

    // A disambiguation page or an empty extract is a bio absence (`(None, None)`).
    async fn fetch_bio(
        &self,
        title: &str,
    ) -> Result<(Option<String>, Option<String>), MetadataError> {
        let url = self
            .config
            .wikipedia_base_url
            .endpoint(&[&WIKIPEDIA_SUMMARY_PATH[..], &[title]].concat());
        let value = self.http.get_json(&url).await?;
        let summary: WikipediaSummary = provider_http::decode(value, "wikipedia summary")?;
        if summary.summary_type.as_deref() == Some(SUMMARY_TYPE_DISAMBIGUATION) {
            return Ok((None, None));
        }
        let bio = summary
            .extract
            .filter(|extract| !extract.trim().is_empty())
            .map(clamp_overview);
        // The stored attribution link keeps the spelling every stored
        // `bio_source_url` already has; the fetched URLs go through `BaseUrl::endpoint`.
        let bio_source_url = bio.as_ref().map(|_| {
            format!(
                "{WIKIPEDIA_ARTICLE_PREFIX}{}",
                path::encode_unreserved(title)
            )
        });
        Ok((bio, bio_source_url))
    }

    fn commons_image_url(&self, filename: &str) -> String {
        let mut url = self
            .config
            .commons_base_url
            .endpoint(&[&COMMONS_FILEPATH_PATH[..], &[filename]].concat());
        url.query_pairs_mut()
            .append_pair(PARAM_WIDTH, &THUMBNAIL_WIDTH.to_string());
        url.into()
    }
}

#[async_trait]
impl ArtistEnrichmentSource for WikimediaClient {
    async fn fetch_artist(&self, qid: &str) -> Result<ArtistEnrichment, MetadataError> {
        Self::fetch_artist(self, qid).await
    }
}

// Wikimedia's throttle window is not the fixed 1 s MusicBrainz window, so no floor is needed.
const DEFAULT_RETRY_POLICY: RetryPolicy = RetryPolicy {
    max_attempts: 3,
    base_backoff_ms: 250,
    max_backoff_ms: 2_000,
};

#[derive(Debug, Deserialize)]
struct WikidataResponse {
    #[serde(default)]
    entities: HashMap<String, WikidataEntity>,
}

#[derive(Debug, Default, Deserialize)]
struct WikidataEntity {
    #[serde(default)]
    claims: HashMap<String, Vec<WikidataClaim>>,
    #[serde(default)]
    sitelinks: HashMap<String, WikidataSitelink>,
}

impl WikidataEntity {
    fn image_filename(&self) -> Option<String> {
        let claim = self.claims.get(CLAIM_IMAGE)?.first()?;
        if claim.mainsnak.snaktype.as_deref() != Some(SNAKTYPE_VALUE) {
            return None;
        }
        claim
            .mainsnak
            .datavalue
            .as_ref()
            .and_then(|datavalue| datavalue.value.as_str())
            .map(str::to_owned)
    }

    fn enwiki_title(&self) -> Option<String> {
        self.sitelinks
            .get(SITELINK_ENWIKI)
            .map(|sitelink| sitelink.title.clone())
    }
}

#[derive(Debug, Deserialize)]
struct WikidataClaim {
    mainsnak: WikidataSnak,
}

#[derive(Debug, Deserialize)]
struct WikidataSnak {
    #[serde(default)]
    snaktype: Option<String>,
    #[serde(default)]
    datavalue: Option<WikidataDataValue>,
}

#[derive(Debug, Deserialize)]
struct WikidataDataValue {
    value: serde_json::Value,
}

#[derive(Debug, Deserialize)]
struct WikidataSitelink {
    title: String,
}

#[derive(Debug, Deserialize)]
struct WikipediaSummary {
    #[serde(default, rename = "type")]
    summary_type: Option<String>,
    #[serde(default)]
    extract: Option<String>,
}
