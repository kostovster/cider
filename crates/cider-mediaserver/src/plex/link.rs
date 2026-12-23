use std::future::Future;
use std::time::Duration;

use cider_core::{MediaType, TmdbId, TvdbId};
use cider_http::error::HttpError;
use serde::Deserialize;

use crate::{PlexClient, PlexError};

use super::albums::{self, EntryRow};
use super::history::{self, GUID_TMDB, GUID_TVDB, GuidRow, INCLUDE_GUIDS, MediaContainer};
use super::{SEGMENT_LIBRARY, SEGMENT_SECTIONS};

/// The longest one lookup of a title may take, whatever number of requests it
/// needs.
pub const PLEX_LOOKUP_DEADLINE: Duration = Duration::from_secs(20);

const SEGMENT_ALL: &str = "all";
const SEGMENT_IDENTITY: &str = "identity";
const PAGE_SIZE: u64 = 500;

/// An item of a Plex server, as the addresses that open it name it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlexItemLink {
    machine: String,
    key: String,
}

impl PlexItemLink {
    // Both ids come from another program and end in an address a browser opens.
    pub(super) fn new(machine: &str, key: &str) -> Option<Self> {
        let plain = !machine.is_empty()
            && machine
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-');
        (plain && albums::is_item_key(key)).then(|| Self {
            machine: machine.to_owned(),
            key: key.to_owned(),
        })
    }

    /// The item in Plex's web app.
    #[must_use]
    pub fn web_url(&self) -> String {
        let Self { machine, key } = self;
        format!(
            "https://app.plex.tv/desktop/#!/server/{machine}/details?key=%2Flibrary%2Fmetadata%2F{key}"
        )
    }

    /// The item in the Plex app of an iPhone or iPad.
    #[must_use]
    pub fn app_url(&self) -> String {
        let Self { machine, key } = self;
        format!("plex://preplay/?metadataKey=%2Flibrary%2Fmetadata%2F{key}&server={machine}")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlexLookup {
    /// No library of the title's kind is chosen; Plex was asked nothing.
    NoLibrary,
    NotListed,
    Listed(PlexItemLink),
}

#[derive(Debug, Deserialize)]
struct VideoRow {
    #[serde(default, rename = "ratingKey")]
    rating_key: Option<String>,
    #[serde(default, rename = "Guid")]
    guids: Vec<GuidRow>,
}

impl PlexClient {
    /// The movie with TMDB id `id`.
    ///
    /// # Errors
    /// [`PlexError`] as Plex failed a request of the lookup;
    /// [`PlexError::Unreachable`] also for an id of the server or the item no
    /// address can carry, and past [`PLEX_LOOKUP_DEADLINE`].
    pub async fn find_movie(&self, id: TmdbId) -> Result<PlexLookup, PlexError> {
        self.lookup(MediaType::Movies, |section| {
            self.video_key(section, format!("{GUID_TMDB}{id}"))
        })
        .await
    }

    /// The series with TVDB id `id`.
    ///
    /// # Errors
    /// [`PlexError`] as Plex failed a request of the lookup;
    /// [`PlexError::Unreachable`] also for an id of the server or the item no
    /// address can carry, and past [`PLEX_LOOKUP_DEADLINE`].
    pub async fn find_series(&self, id: TvdbId) -> Result<PlexLookup, PlexError> {
        self.lookup(MediaType::Tv, |section| {
            self.video_key(section, format!("{GUID_TVDB}{id}"))
        })
        .await
    }

    pub(super) async fn lookup<'client, F, Fut>(
        &'client self,
        media: MediaType,
        find: F,
    ) -> Result<PlexLookup, PlexError>
    where
        F: FnOnce(&'client str) -> Fut,
        Fut: Future<Output = Result<Option<String>, PlexError>>,
    {
        let Some(section) = self.config.sections.section_for(media) else {
            return Ok(PlexLookup::NoLibrary);
        };
        let found = async {
            match find(section).await? {
                Some(key) => self.link_to(&key).await.map(PlexLookup::Listed),
                None => Ok(PlexLookup::NotListed),
            }
        };
        tokio::time::timeout(PLEX_LOOKUP_DEADLINE, found)
            .await
            .unwrap_or(Err(PlexError::Unreachable {
                source: HttpError::Timeout,
            }))
    }

    async fn link_to(&self, key: &str) -> Result<PlexItemLink, PlexError> {
        let url = self.endpoint_url(&[SEGMENT_IDENTITY]);
        let server: MediaContainer<EntryRow> = self.fetch_container(&url, &[]).await?;
        PlexItemLink::new(
            server.machine_identifier.as_deref().unwrap_or_default(),
            key,
        )
        .ok_or_else(|| unusable("the server's or the item's id"))
    }

    async fn video_key(&self, section: &str, guid: String) -> Result<Option<String>, PlexError> {
        let mut url = self.endpoint_url(&[SEGMENT_LIBRARY, SEGMENT_SECTIONS, section, SEGMENT_ALL]);
        url.query_pairs_mut().extend_pairs([INCLUDE_GUIDS]);
        let mut start = 0_u64;
        let listed = loop {
            let page: MediaContainer<VideoRow> = self
                .fetch_container(&url, &history::page_of(start, PAGE_SIZE))
                .await?;
            let total = page.total();
            let next = page
                .metadata
                .iter()
                .fold(start, |next, _row| next.strict_add(1));
            let listed = page.metadata.into_iter().find(|row| {
                row.guids
                    .iter()
                    .any(|own| own.id.as_deref() == Some(guid.as_str()))
            });
            if listed.is_some() || next == start || total <= next {
                break listed;
            }
            start = next;
        };
        listed.map(|row| item_key(row.rating_key)).transpose()
    }
}

/// The key of a listed item, for a request path or a link.
pub fn item_key(raw: Option<String>) -> Result<String, PlexError> {
    raw.filter(|key| albums::is_item_key(key))
        .ok_or_else(|| unusable("an item's key"))
}

fn unusable(what: &str) -> PlexError {
    PlexError::Unreachable {
        source: HttpError::Decode(format!("{what} is none cider can use")),
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::net::TcpListener;

    use cider_core::{TmdbId, TvdbId};
    use cider_http::error::HttpError;
    use cider_http::retry::DEFAULT_POLICY;
    use serde_json::json;
    use tokio::time::Instant;
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer};

    use crate::{PlexError, PlexSections};

    use super::super::mock;
    use super::{PLEX_LOOKUP_DEADLINE, PlexItemLink, PlexLookup};

    const MOVIES_1: &str = include_str!("../../tests/fixtures/plex/movies-1.json");
    const MOVIES_2: &str = include_str!("../../tests/fixtures/plex/movies-2.json");
    const SERIES: &str = include_str!("../../tests/fixtures/plex/series-1.json");

    #[tokio::test]
    async fn a_movie_is_found_by_its_tmdb_id_on_a_later_page() {
        let server = mock::plex().await;
        page(&server, "1", "0", MOVIES_1).await;
        page(&server, "1", "3", MOVIES_2).await;

        let found = mock::client(&server).find_movie(tmdb(273_481)).await;

        assert_eq!(mock::listed("104"), found.expect("the lookup ends"));
        assert_eq!(
            vec![
                "/library/sections/1/all?includeGuids=1",
                "/library/sections/1/all?includeGuids=1",
                "/identity",
            ],
            mock::asked(&server).await,
        );
    }

    #[tokio::test]
    async fn a_series_is_found_by_its_tvdb_id() {
        let server = mock::plex().await;
        page(&server, "2", "0", SERIES).await;

        let found = mock::client(&server).find_series(tvdb(280_619)).await;

        assert_eq!(mock::listed("202"), found.expect("the lookup ends"));
    }

    #[tokio::test]
    async fn an_entry_with_another_id_is_not_the_movie() {
        let server = mock::plex().await;
        page(&server, "1", "0", MOVIES_1).await;
        page(&server, "1", "3", MOVIES_2).await;

        // Arrival's own TVDB id, which no movie has as its TMDB id.
        let found = mock::client(&server).find_movie(tmdb(2283)).await;

        assert_eq!(PlexLookup::NotListed, found.expect("the lookup ends"));
        assert_eq!(
            2,
            mock::asked(&server).await.len(),
            "both pages are read, and the server's id is not asked for",
        );
    }

    #[tokio::test]
    async fn a_library_that_ends_short_of_its_own_count_is_read_once() {
        let server = mock::plex().await;
        page(&server, "1", "0", MOVIES_1).await;
        let nothing = json!({ "MediaContainer": { "size": 0, "totalSize": 4 } }).to_string();
        page(&server, "1", "3", &nothing).await;

        let found = mock::client(&server).find_movie(tmdb(273_481)).await;

        assert_eq!(PlexLookup::NotListed, found.expect("the lookup ends"));
        assert_eq!(2, mock::asked(&server).await.len(), "an empty page ends it");
    }

    #[tokio::test]
    async fn a_video_with_no_library_asks_plex_nothing() {
        let server = mock::plex().await;
        let plex = mock::client_over(&server, PlexSections::default());

        let found = [
            plex.find_movie(tmdb(1)).await,
            plex.find_series(tvdb(1)).await,
        ];

        for lookup in found {
            assert_eq!(PlexLookup::NoLibrary, lookup.expect("nothing can fail"));
        }
        assert_eq!(Vec::<String>::new(), mock::asked(&server).await);
    }

    #[test]
    fn a_link_names_the_server_and_the_item_and_nothing_else() {
        let link = PlexItemLink::new("ab-12", "104").expect("both ids are plain");

        assert_eq!(
            (
                "https://app.plex.tv/desktop/#!/server/ab-12/details?key=%2Flibrary%2Fmetadata%2F104",
                "plex://preplay/?metadataKey=%2Flibrary%2Fmetadata%2F104&server=ab-12",
            ),
            (link.web_url().as_str(), link.app_url().as_str()),
        );
    }

    #[test]
    fn an_id_that_is_no_plain_word_makes_no_link() {
        for (machine, key) in [
            ("", "104"),
            ("ab 12", "104"),
            ("ab/../x", "104"),
            ("ab#x", "104"),
            ("ab&token=1", "104"),
            ("äb", "104"),
            ("ab12", ""),
            ("ab12", "10a"),
            ("ab12", "104/children"),
            ("ab12", "104&server=evil"),
            ("ab12", "١٠٤"),
            ("ab12", "-1"),
        ] {
            assert_eq!(
                None,
                PlexItemLink::new(machine, key),
                "{machine:?} and {key:?}",
            );
        }
    }

    #[tokio::test]
    async fn a_server_naming_itself_in_no_plain_word_is_a_failure_and_no_link() {
        for identity in [
            json!({ "MediaContainer": { "machineIdentifier": "evil/#x?token=1" } }),
            json!({ "MediaContainer": { "size": 0 } }),
        ] {
            let server = MockServer::start().await;
            mock::answers(&server, "/identity", &identity.to_string()).await;
            page(&server, "1", "0", MOVIES_1).await;

            let failed = mock::client(&server).find_movie(tmdb(329_865)).await;

            assert!(
                matches!(
                    failed,
                    Err(PlexError::Unreachable {
                        source: HttpError::Decode(_)
                    })
                ),
                "got {failed:?}",
            );
        }
    }

    #[tokio::test]
    async fn the_links_never_carry_the_token_nor_the_server_s_address() {
        let server = mock::plex().await;
        page(&server, "1", "0", MOVIES_1).await;

        let found = mock::client(&server)
            .find_movie(tmdb(329_865))
            .await
            .expect("the lookup ends");

        let PlexLookup::Listed(link) = found else {
            panic!("the movie is listed: {found:?}");
        };
        let rendered = format!("{} {} {link:?}", link.web_url(), link.app_url());
        assert!(!rendered.contains(mock::TOKEN), "{rendered}");
        assert!(!rendered.contains("127.0.0.1"), "{rendered}");
    }

    // The paused clock runs on to the next timer whenever the lookup waits for the server.
    #[tokio::test(start_paused = true)]
    async fn a_hanging_plex_fails_the_lookup_at_its_deadline() {
        // Its backlog takes each connection, and nothing ever answers one.
        let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
        let address = listener.local_addr().expect("its address");
        let plex = mock::client_at(
            &format!("http://{address}"),
            mock::all_sections(),
            DEFAULT_POLICY,
        );

        let started = Instant::now();
        let failed = plex.find_movie(tmdb(1)).await;

        assert!(
            matches!(
                failed,
                Err(PlexError::Unreachable {
                    source: HttpError::Timeout
                })
            ),
            "got {failed:?}",
        );
        assert_eq!(PLEX_LOOKUP_DEADLINE, started.elapsed());
        drop(listener);
    }

    fn tmdb(id: u32) -> TmdbId {
        TmdbId::try_from(id).expect("a TMDB id")
    }

    fn tvdb(id: u32) -> TvdbId {
        TvdbId::try_from(id).expect("a TVDB id")
    }

    async fn page(server: &MockServer, section: &str, start: &str, body: &str) {
        Mock::given(method("GET"))
            .and(path(format!("/library/sections/{section}/all")))
            .and(query_param("includeGuids", "1"))
            .and(header("X-Plex-Container-Start", start))
            .and(header("X-Plex-Container-Size", "500"))
            .respond_with(mock::json_answer(body))
            .mount(server)
            .await;
    }
}
