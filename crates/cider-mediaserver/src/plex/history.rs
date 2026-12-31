//! Plex watch-history + account + GUID-lookup surface.
//!
//! Every request goes under the client's rate limit and retry policy
//! and sends `Accept: application/json` (Plex answers XML without it). Bodies
//! are read via `read_body_capped` so a hostile response cannot exhaust
//! memory. The token stays in the query param; it never lands in an error.

use cider_core::{TmdbId, TvdbId};
use cider_http::error::{self, HttpError};
use serde::Deserialize;

use crate::{PlexClient, PlexError};

const SEGMENT_ACCOUNTS: &str = "accounts";
const SEGMENTS_HISTORY: [&str; 4] = ["status", "sessions", "history", "all"];
const SEGMENT_LIBRARY: &str = "library";
const SEGMENT_METADATA: &str = "metadata";
const QUERY_INCLUDE_GUIDS: &str = "includeGuids";
const HEADER_CONTAINER_START: &str = "X-Plex-Container-Start";
const HEADER_CONTAINER_SIZE: &str = "X-Plex-Container-Size";
// `Accept` header value selecting JSON (Plex defaults to XML).
const ACCEPT_JSON: &str = "application/json";

const TYPE_MOVIE: &str = "movie";
const TYPE_EPISODE: &str = "episode";

// GUID scheme prefixes on a `Guid` entry (`tmdb://603`).
const GUID_TMDB: &str = "tmdb://";
const GUID_TVDB: &str = "tvdb://";

/// One server-local Plex account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlexAccount {
    /// Plex-local account id (`accountID` on history rows).
    pub id: i64,
    /// Display name; may be empty on placeholder rows.
    pub name: String,
}

/// The media kind of a history row / library item, from Plex's `type` string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlexWatchKind {
    Movie,
    Episode,
    /// Anything else (music track, clip, …) — never cleaned.
    Other,
}

impl PlexWatchKind {
    fn parse(raw: Option<&str>) -> Self {
        match raw {
            Some(TYPE_MOVIE) => Self::Movie,
            Some(TYPE_EPISODE) => Self::Episode,
            _ => Self::Other,
        }
    }
}

/// One watch event from the server history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlexHistoryEntry {
    /// Library rating key of the watched item, when the item still exists.
    pub rating_key: Option<String>,
    /// What was watched.
    pub kind: PlexWatchKind,
    /// The account that watched it, when the row carries one.
    pub account_id: Option<i64>,
    /// When it was watched (Unix seconds), when the row carries one.
    pub viewed_at: Option<i64>,
}

/// One page of watch history plus the server-reported total row count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlexHistoryPage {
    /// The page's entries, server order (newest first).
    pub entries: Vec<PlexHistoryEntry>,
    /// Total history rows on the server (for paging termination).
    pub total_size: u64,
}

/// A library item resolved from a rating key, carrying the external-GUID
/// anchors and (for an episode) its position within the show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlexItemMeta {
    /// What the item is.
    pub kind: PlexWatchKind,
    /// Display title (episode title for an episode).
    pub title: String,
    /// TMDB id, from the first `tmdb://` GUID holding a valid one.
    pub tmdb_id: Option<TmdbId>,
    /// TVDB id, from the first `tvdb://` GUID holding a valid one. For an
    /// episode this is the *episode-level* TVDB id, not the show's — the show
    /// join goes through [`Self::grandparent_rating_key`].
    pub tvdb_id: Option<TvdbId>,
    /// The owning show's rating key (episodes only).
    pub grandparent_rating_key: Option<String>,
    /// Season number within the show (episodes only; Plex `parentIndex`).
    pub season_number: Option<u16>,
    /// Episode number within the season (episodes only; Plex `index`).
    pub episode_number: Option<u16>,
}

impl PlexClient {
    /// List the server-local accounts (`GET /accounts`).
    ///
    /// Placeholder rows (a non-positive id) are dropped: only real accounts count.
    ///
    /// # Errors
    /// Maps exactly as `PlexClient::refresh`: `401` → [`PlexError::AuthFailed`],
    /// `404` → [`PlexError::NotFound`], `3xx` → [`PlexError::Redirected`], other
    /// `4xx` → [`PlexError::Rejected`], an egress refusal → [`PlexError::EgressRefused`],
    /// transport / `5xx` / an unreadable body → [`PlexError::Unreachable`].
    pub async fn accounts(&self) -> Result<Vec<PlexAccount>, PlexError> {
        let url = self.endpoint_url(&[SEGMENT_ACCOUNTS]);
        let container: MediaContainer<AccountRow> = self.fetch_container(&url, &[]).await?;
        Ok(container
            .accounts
            .into_iter()
            .filter(|account| 0 < account.id)
            .map(|account| PlexAccount {
                id: account.id,
                name: account.name.unwrap_or_default(),
            })
            .collect())
    }

    /// Fetch one page of the server watch history
    /// (`GET /status/sessions/history/all`), `size` rows starting at `start`.
    ///
    /// # Errors
    /// Maps exactly as [`PlexClient::accounts`].
    pub async fn history_page(&self, start: u64, size: u64) -> Result<PlexHistoryPage, PlexError> {
        let url = self.endpoint_url(&SEGMENTS_HISTORY);
        let Page { rows, total } = self.fetch_page::<HistoryRow>(&url, start, size).await?;
        let entries = rows
            .into_iter()
            .map(|row| PlexHistoryEntry {
                rating_key: row.rating_key,
                kind: PlexWatchKind::parse(row.item_type.as_deref()),
                account_id: row.account_id,
                viewed_at: row.viewed_at,
            })
            .collect();
        Ok(PlexHistoryPage {
            entries,
            total_size: total,
        })
    }

    /// Resolve a rating key to its library item with external GUIDs
    /// (`GET /library/metadata/{key}?includeGuids=1`).
    ///
    /// Returns `Ok(None)` when the item no longer exists (`404`) — history
    /// rows outlive their items, so a vanished item is an expected skip, not
    /// a failure.
    ///
    /// # Errors
    /// Maps exactly as [`PlexClient::accounts`] for every non-404 failure.
    pub async fn item_meta(&self, rating_key: &str) -> Result<Option<PlexItemMeta>, PlexError> {
        let mut url = self.endpoint_url(&[SEGMENT_LIBRARY, SEGMENT_METADATA, rating_key]);
        url.query_pairs_mut().append_pair(QUERY_INCLUDE_GUIDS, "1");
        let container: MediaContainer<MetadataRow> = match self.fetch_container(&url, &[]).await {
            Ok(container) => container,
            Err(PlexError::NotFound { .. }) => return Ok(None),
            Err(err) => return Err(err),
        };
        Ok(container.metadata.into_iter().next().map(to_item_meta))
    }

    /// `size` of the `Metadata` rows `url` lists, from the row `start` on. A
    /// server that knows no paging answers all of them at once.
    pub(crate) async fn fetch_page<T: serde::de::DeserializeOwned>(
        &self,
        url: &url::Url,
        start: u64,
        size: u64,
    ) -> Result<Page<T>, PlexError> {
        let paging = [
            (HEADER_CONTAINER_START, start.to_string()),
            (HEADER_CONTAINER_SIZE, size.to_string()),
        ];
        let container = self.fetch_container(url, &paging).await?;
        Ok(Page {
            total: container.total_size.unwrap_or(container.size),
            rows: container.metadata,
        })
    }

    /// GET `url` (with optional extra `headers`) expecting a JSON
    /// `MediaContainer` envelope, under the shared rate limit + retry policy.
    pub(crate) async fn fetch_container<T: serde::de::DeserializeOwned>(
        &self,
        url: &url::Url,
        headers: &[(&str, String)],
    ) -> Result<MediaContainer<T>, PlexError> {
        let value = self
            .run(|| async {
                let mut req = self.http.get(url.clone()).header("Accept", ACCEPT_JSON);
                for (name, value) in headers {
                    req = req.header(*name, value);
                }
                let resp = error::send_ok(req).await?;
                let bytes = error::read_body_capped(resp).await?;
                // serde's message quotes response values, which can echo the
                // token back to a caller, so only the position is kept.
                serde_json::from_slice::<Envelope<T>>(&bytes).map_err(|err| {
                    HttpError::Decode(format!(
                        "unexpected JSON at line {} column {}",
                        err.line(),
                        err.column()
                    ))
                })
            })
            .await
            .map_err(|err| super::map_http_error(err, url.path()))?;
        Ok(value.media_container)
    }
}

fn to_item_meta(row: MetadataRow) -> PlexItemMeta {
    PlexItemMeta {
        kind: PlexWatchKind::parse(row.item_type.as_deref()),
        title: row.title.unwrap_or_default(),
        tmdb_id: first_valid_id::<TmdbId>(&row.guids, GUID_TMDB),
        tvdb_id: first_valid_id::<TvdbId>(&row.guids, GUID_TVDB),
        grandparent_rating_key: row.grandparent_rating_key,
        season_number: index_to_u16(row.parent_index),
        episode_number: index_to_u16(row.index),
    }
}

// A malformed, zero or out-of-range id is passed over, never an error — one junk GUID must not fail the item or hide a later valid one.
fn first_valid_id<Id: TryFrom<u32>>(guids: &[GuidRow], prefix: &str) -> Option<Id> {
    guids
        .iter()
        .filter_map(|guid| guid.id.as_deref()?.strip_prefix(prefix))
        .filter_map(|raw| raw.parse::<u32>().ok())
        .find_map(|number| Id::try_from(number).ok())
}

// Narrow an untrusted Plex index (`i64`) to a `u16` position, dropping negative / oversized values to `None`.
fn index_to_u16(raw: Option<i64>) -> Option<u16> {
    raw.and_then(|value| u16::try_from(value).ok())
}

#[derive(Debug, Deserialize)]
struct Envelope<T> {
    #[serde(rename = "MediaContainer")]
    media_container: MediaContainer<T>,
}

/// A generic Plex container: a size pair plus the rows under the
/// endpoint-specific key (`Account`, `Metadata` or `Directory`).
#[derive(Debug, Deserialize)]
pub struct MediaContainer<T> {
    #[serde(default)]
    size: u64,
    #[serde(default, rename = "totalSize")]
    total_size: Option<u64>,
    // `default = "Vec::new"` (not bare `default`) so serde's derive does not
    // demand a spurious `T: Default` bound for the generic row type.
    #[serde(default = "Vec::new", rename = "Account")]
    accounts: Vec<T>,
    #[serde(default = "Vec::new", rename = "Metadata")]
    pub metadata: Vec<T>,
    #[serde(default = "Vec::new", rename = "Directory")]
    pub directories: Vec<T>,
}

/// A part of the rows a read lists.
pub struct Page<T> {
    pub rows: Vec<T>,
    /// How many rows the server names in all.
    pub total: u64,
}

#[derive(Debug, Deserialize)]
struct AccountRow {
    #[serde(default)]
    id: i64,
    #[serde(default)]
    name: Option<String>,
}

// Every field is optional — history rows for deleted items drop their `ratingKey`, and hostile/partial rows must not fail the page.
#[derive(Debug, Deserialize)]
struct HistoryRow {
    #[serde(default, rename = "ratingKey")]
    rating_key: Option<String>,
    #[serde(default, rename = "type")]
    item_type: Option<String>,
    #[serde(default, rename = "accountID")]
    account_id: Option<i64>,
    #[serde(default, rename = "viewedAt")]
    viewed_at: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct MetadataRow {
    #[serde(default, rename = "type")]
    item_type: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default, rename = "Guid")]
    guids: Vec<GuidRow>,
    #[serde(default, rename = "grandparentRatingKey")]
    grandparent_rating_key: Option<String>,
    #[serde(default, rename = "parentIndex")]
    parent_index: Option<i64>,
    #[serde(default)]
    index: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct GuidRow {
    #[serde(default)]
    id: Option<String>,
}

#[cfg(test)]
mod test {
    use cider_common::base_url::BaseUrl;
    use cider_common::config::SecretString;
    use cider_core::{TmdbId, TvdbId};
    use cider_http::test_util;
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::{PlexItemMeta, PlexWatchKind};
    use crate::{PlexClient, PlexConfig, PlexError, PlexSections};

    const TEST_TOKEN: &str = "plex-token-xyz";

    fn client_for(server: &MockServer) -> PlexClient {
        let url = BaseUrl::parse(&server.uri()).expect("server uri");
        PlexClient::create(
            PlexConfig::new(
                url,
                SecretString::new(TEST_TOKEN),
                PlexSections::default(),
                test_util::open_egress(),
            ),
            test_util::roomy_bucket(),
            test_util::fast_retry(3),
        )
        .expect("client build")
    }

    #[tokio::test]
    async fn accounts_lists_real_accounts_and_drops_placeholders() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/accounts"))
            .and(query_param("X-Plex-Token", TEST_TOKEN))
            .and(header("Accept", "application/json"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "MediaContainer": {
                    "size": 4,
                    "Account": [
                        { "id": 0, "name": "" },
                        { "id": 1, "name": "owner" },
                        { "id": 180_003_214, "name": "friend" },
                        { "id": 733_817_871, "name": "other" }
                    ]
                }
            })))
            .expect(1)
            .mount(&server)
            .await;
        let accounts = client_for(&server).accounts().await.expect("accounts");
        assert_eq!(3, accounts.len(), "the id-0 placeholder is dropped");
        assert_eq!(1, accounts[0].id);
        assert_eq!("owner", accounts[0].name);
    }

    #[tokio::test]
    async fn history_page_sends_paging_headers_and_maps_rows() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/status/sessions/history/all"))
            .and(header("X-Plex-Container-Start", "50"))
            .and(header("X-Plex-Container-Size", "25"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "MediaContainer": {
                    "size": 3,
                    "totalSize": 120,
                    "Metadata": [
                        { "ratingKey": "101", "type": "movie", "accountID": 1, "viewedAt": 1_700_000_000 },
                        { "ratingKey": "202", "type": "episode", "accountID": 2, "viewedAt": 1_700_000_100 },
                        { "type": "movie", "accountID": 1, "viewedAt": 1_700_000_200 }
                    ]
                }
            })))
            .expect(1)
            .mount(&server)
            .await;
        let page = client_for(&server)
            .history_page(50, 25)
            .await
            .expect("history page");
        assert_eq!(120, page.total_size);
        assert_eq!(3, page.entries.len());
        assert_eq!(Some("101".to_owned()), page.entries[0].rating_key);
        assert_eq!(PlexWatchKind::Movie, page.entries[0].kind);
        assert_eq!(Some(1), page.entries[0].account_id);
        assert_eq!(Some(1_700_000_000), page.entries[0].viewed_at);
        assert_eq!(PlexWatchKind::Episode, page.entries[1].kind);
        assert_eq!(
            None, page.entries[2].rating_key,
            "a deleted item's row keeps no rating key and still parses",
        );
    }

    #[tokio::test]
    async fn item_meta_parses_movie_guids() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/library/metadata/101"))
            .and(query_param("includeGuids", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "MediaContainer": {
                    "size": 1,
                    "Metadata": [{
                        "ratingKey": "101",
                        "type": "movie",
                        "title": "The Matrix",
                        "Guid": [
                            { "id": "imdb://tt0133093" },
                            { "id": "tmdb://603" },
                            { "id": "tvdb://12345" }
                        ]
                    }]
                }
            })))
            .expect(1)
            .mount(&server)
            .await;
        let meta = client_for(&server)
            .item_meta("101")
            .await
            .expect("item meta")
            .expect("present");
        assert_eq!(PlexWatchKind::Movie, meta.kind);
        assert_eq!("The Matrix", meta.title);
        assert_eq!(
            Some(TmdbId::try_from(603_u32).expect("tmdb id")),
            meta.tmdb_id
        );
        assert_eq!(
            Some(TvdbId::try_from(12_345_u32).expect("tvdb id")),
            meta.tvdb_id
        );
        assert_eq!(None, meta.season_number);
    }

    #[tokio::test]
    async fn a_zero_id_guid_does_not_hide_a_later_valid_one() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/library/metadata/101"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "MediaContainer": {
                    "size": 1,
                    "Metadata": [{
                        "ratingKey": "101",
                        "type": "movie",
                        "title": "The Matrix",
                        "Guid": [
                            { "id": "tmdb://0" },
                            { "id": "tmdb://603" },
                            { "id": "tvdb://0" },
                            { "id": "tvdb://12345" }
                        ]
                    }]
                }
            })))
            .mount(&server)
            .await;
        let meta = client_for(&server)
            .item_meta("101")
            .await
            .expect("item meta")
            .expect("present");
        let expected = PlexItemMeta {
            kind: PlexWatchKind::Movie,
            title: "The Matrix".to_owned(),
            tmdb_id: Some(TmdbId::try_from(603_u32).expect("tmdb id")),
            tvdb_id: Some(TvdbId::try_from(12_345_u32).expect("tvdb id")),
            grandparent_rating_key: None,
            season_number: None,
            episode_number: None,
        };
        assert_eq!(
            expected, meta,
            "tmdb://0 and tvdb://0 are passed over for the valid ids after them",
        );
    }

    #[tokio::test]
    async fn item_meta_parses_episode_position_and_grandparent() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/library/metadata/202"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "MediaContainer": {
                    "size": 1,
                    "Metadata": [{
                        "ratingKey": "202",
                        "type": "episode",
                        "title": "Pilot",
                        "grandparentRatingKey": "900",
                        "parentIndex": 1,
                        "index": 3,
                        "Guid": [{ "id": "tvdb://5555555" }]
                    }]
                }
            })))
            .mount(&server)
            .await;
        let meta = client_for(&server)
            .item_meta("202")
            .await
            .expect("item meta")
            .expect("present");
        assert_eq!(PlexWatchKind::Episode, meta.kind);
        assert_eq!(Some("900".to_owned()), meta.grandparent_rating_key);
        assert_eq!(Some(1), meta.season_number);
        assert_eq!(Some(3), meta.episode_number);
        assert_eq!(
            Some(TvdbId::try_from(5_555_555_u32).expect("tvdb id")),
            meta.tvdb_id
        );
    }

    #[tokio::test]
    async fn item_meta_404_is_none() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/library/metadata/gone"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        let meta = client_for(&server).item_meta("gone").await.expect("ok");
        assert_eq!(None, meta, "a deleted item is a skip, not an error");
    }

    #[tokio::test]
    async fn a_plex_404_names_the_path_it_asked_for() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/status/sessions/history/all"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        let err = client_for(&server)
            .history_page(0, 25)
            .await
            .expect_err("a 404 fails");
        assert_eq!(
            "plex answered not found for `/status/sessions/history/all`",
            err.to_string(),
            "a history 404 names its path, not a library section",
        );
    }

    #[tokio::test]
    async fn accounts_auth_failure_does_not_leak_token() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/accounts"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
        let err = client_for(&server)
            .accounts()
            .await
            .expect_err("401 must error");
        assert!(matches!(err, PlexError::AuthFailed { .. }), "got {err:?}");
        assert!(!err.to_string().contains(TEST_TOKEN));
    }

    #[tokio::test]
    async fn malformed_container_is_a_typed_error() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/accounts"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"nope": true})),
            )
            .mount(&server)
            .await;
        let err = client_for(&server)
            .accounts()
            .await
            .expect_err("a body without MediaContainer must error");
        assert!(matches!(err, PlexError::Unreachable { .. }), "got {err:?}");
    }
}
