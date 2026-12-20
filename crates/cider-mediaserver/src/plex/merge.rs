use std::cmp::Reverse;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use cider_common::redact;
use cider_core::MediaType;
use cider_http::error;
use serde::Deserialize;

use crate::{PlexClient, PlexError};

use super::history::MediaContainer;
use super::{DirectoryRow, PROVIDER, SEGMENT_LIBRARY, SEGMENT_SECTIONS};

const SEGMENT_SEARCH: &str = "search";
const SEGMENT_METADATA: &str = "metadata";
const SEGMENT_CHILDREN: &str = "children";
const SEGMENT_MERGE: &str = "merge";
const QUERY_TYPE: &str = "type";
// Plex's search type code for an album.
const TYPE_ALBUM: &str = "9";
const QUERY_TITLE: &str = "title";
const QUERY_IDS: &str = "ids";

/// An album cider holds: its title, its artist's name, and the path of each of
/// its files relative to the library root folder it lies under.
#[derive(Debug)]
pub struct HeldAlbum {
    title: String,
    artist: String,
    files: HashSet<PathBuf>,
}

impl HeldAlbum {
    /// The album titled `title` by `artist` whose files lie at `files`, each
    /// read relative to the deepest of `roots` it lies under; a file under no
    /// root is left out.
    #[must_use]
    pub fn new<F>(title: String, artist: String, files: &[F], roots: &[PathBuf]) -> Self
    where
        F: AsRef<Path>,
    {
        let files = files
            .iter()
            .filter_map(|file| {
                roots
                    .iter()
                    .filter_map(|root| file.as_ref().strip_prefix(root).ok())
                    .min_by_key(|relative| relative.components().count())
                    .map(Path::to_path_buf)
            })
            .collect();
        Self {
            title,
            artist,
            files,
        }
    }

    fn by_its_artist(&self, entry: &EntryRow) -> bool {
        entry.artist.as_deref() == Some(self.artist.as_str())
    }

    fn holds_every(&self, tracks: &[TrackRow], locations: &[PathBuf]) -> bool {
        !tracks.is_empty()
            && tracks.iter().all(|track| {
                let mut files = track
                    .media
                    .iter()
                    .flat_map(|media| &media.parts)
                    .map(|part| part.file.as_deref())
                    .peekable();
                files.peek().is_some()
                    && files
                        .all(|file| file.is_some_and(|file| self.holds(Path::new(file), locations)))
            })
    }

    fn holds(&self, plex_file: &Path, locations: &[PathBuf]) -> bool {
        locations.iter().any(|location| {
            plex_file
                .strip_prefix(location)
                .is_ok_and(|relative| self.files.contains(relative))
        })
    }
}

struct Merged {
    kept: String,
    merged: usize,
}

impl PlexClient {
    /// Ask Plex to merge the split album entries of each of `albums`, best-effort.
    ///
    /// Album by album, each under `timeout`, the entries of its title and artist
    /// whose every track is a file of the album merge into the one with the most
    /// tracks. A failure or timeout logs one `warn!` and the next album is still
    /// asked, a sent merge one `debug!`, each naming `site`; no music section
    /// sends nothing.
    pub async fn merge_split_albums(
        &self,
        albums: &[HeldAlbum],
        timeout: Duration,
        site: &'static str,
    ) {
        let Some(section) = self.config.sections.section_for(MediaType::Music) else {
            return;
        };
        if albums.is_empty() {
            return;
        }
        if let Some(locations) = self.music_locations(section, timeout, site).await {
            for album in albums {
                self.merge_reported(section, &locations, album, timeout, site)
                    .await;
            }
        }
    }

    async fn music_locations(
        &self,
        section: &str,
        timeout: Duration,
        site: &'static str,
    ) -> Option<Vec<PathBuf>> {
        match tokio::time::timeout(timeout, self.section_locations(section)).await {
            Ok(Ok(locations)) => Some(locations),
            Ok(Err(err)) => {
                tracing::warn!(
                    provider = PROVIDER,
                    site,
                    error = %redact::log_excerpt(&err.to_string()),
                    "plex music section could not be read; no album entries merged (non-fatal)",
                );
                None
            }
            Err(_elapsed) => {
                tracing::warn!(
                    provider = PROVIDER,
                    site,
                    timeout_secs = timeout.as_secs_f64(),
                    "plex music section read timed out; no album entries merged (non-fatal)",
                );
                None
            }
        }
    }

    async fn merge_reported(
        &self,
        section: &str,
        locations: &[PathBuf],
        album: &HeldAlbum,
        timeout: Duration,
        site: &'static str,
    ) {
        let merge = self.merge_split_album(section, locations, album);
        match tokio::time::timeout(timeout, merge).await {
            Ok(Ok(Some(Merged { kept, merged }))) => {
                tracing::debug!(
                    provider = PROVIDER,
                    album = %album.title,
                    site,
                    kept = kept.as_str(),
                    merged,
                    "plex album entries merged",
                );
            }
            Ok(Ok(None)) => {}
            Ok(Err(err)) => {
                tracing::warn!(
                    provider = PROVIDER,
                    album = %album.title,
                    site,
                    error = %redact::log_excerpt(&err.to_string()),
                    "plex album entries could not be merged (non-fatal)",
                );
            }
            Err(_elapsed) => {
                tracing::warn!(
                    provider = PROVIDER,
                    album = %album.title,
                    site,
                    timeout_secs = timeout.as_secs_f64(),
                    "plex album entry merge timed out (non-fatal)",
                );
            }
        }
    }

    async fn section_locations(&self, section: &str) -> Result<Vec<PathBuf>, PlexError> {
        let url = self.endpoint_url(&[SEGMENT_LIBRARY, SEGMENT_SECTIONS]);
        let container: MediaContainer<DirectoryRow> = self.fetch_container(&url, &[]).await?;
        Ok(container
            .directories
            .into_iter()
            .filter(|row| row.key.as_deref() == Some(section))
            .flat_map(|row| row.locations)
            .filter_map(|location| location.path.map(PathBuf::from))
            .collect())
    }

    async fn album_entries(
        &self,
        section: &str,
        album: &HeldAlbum,
    ) -> Result<Vec<String>, PlexError> {
        let mut url =
            self.endpoint_url(&[SEGMENT_LIBRARY, SEGMENT_SECTIONS, section, SEGMENT_SEARCH]);
        url.query_pairs_mut()
            .append_pair(QUERY_TYPE, TYPE_ALBUM)
            .append_pair(QUERY_TITLE, &album.title);
        let container: MediaContainer<EntryRow> = self.fetch_container(&url, &[]).await?;
        Ok(container
            .metadata
            .into_iter()
            .filter(|row| album.by_its_artist(row))
            .filter_map(|row| row.rating_key)
            .filter(|key| !key.is_empty() && key.bytes().all(|byte| byte.is_ascii_digit()))
            .collect())
    }

    async fn entry_tracks(&self, key: &str) -> Result<Vec<TrackRow>, PlexError> {
        let url = self.endpoint_url(&[SEGMENT_LIBRARY, SEGMENT_METADATA, key, SEGMENT_CHILDREN]);
        let container: MediaContainer<TrackRow> = self.fetch_container(&url, &[]).await?;
        Ok(container.metadata)
    }

    async fn merge_entries(&self, kept: &str, others: &[String]) -> Result<(), PlexError> {
        let mut url = self.endpoint_url(&[SEGMENT_LIBRARY, SEGMENT_METADATA, kept, SEGMENT_MERGE]);
        url.query_pairs_mut()
            .append_pair(QUERY_IDS, &others.join(","));
        self.run(|| async { error::send_ok(self.http.put(url.clone())).await.map(drop) })
            .await
            .map_err(|err| super::map_http_error(err, url.path()))
    }

    async fn merge_split_album(
        &self,
        section: &str,
        locations: &[PathBuf],
        album: &HeldAlbum,
    ) -> Result<Option<Merged>, PlexError> {
        let mut whole = Vec::new();
        for key in self.album_entries(section, album).await? {
            let tracks = self.entry_tracks(&key).await?;
            if album.holds_every(&tracks, locations) {
                whole.push((key, tracks.len()));
            }
        }
        // A stable sort keeps Plex's order among entries of as many tracks.
        whole.sort_by_key(|(_, tracks)| Reverse(*tracks));
        let mut keys = whole.into_iter().map(|(key, _)| key);
        let kept = keys.next();
        let others: Vec<String> = keys.collect();
        match kept {
            Some(kept) if !others.is_empty() => {
                self.merge_entries(&kept, &others).await?;
                Ok(Some(Merged {
                    kept,
                    merged: others.len(),
                }))
            }
            _ => Ok(None),
        }
    }
}

// Every field is optional so a partial row is skipped rather than failing the listing.
#[derive(Debug, Deserialize)]
struct EntryRow {
    #[serde(default, rename = "ratingKey")]
    rating_key: Option<String>,
    #[serde(default, rename = "parentTitle")]
    artist: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TrackRow {
    #[serde(default, rename = "Media")]
    media: Vec<MediaRow>,
}

#[derive(Debug, Deserialize)]
struct MediaRow {
    #[serde(default, rename = "Part")]
    parts: Vec<PartRow>,
}

#[derive(Debug, Deserialize)]
struct PartRow {
    #[serde(default)]
    file: Option<String>,
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::path::PathBuf;
    use std::time::Duration;

    use cider_common::base_url::BaseUrl;
    use cider_common::config::SecretString;
    use cider_http::retry::RetryPolicy;
    use cider_http::test_util;
    use serde_json::{Value, json};
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use crate::{PlexClient, PlexConfig, PlexSections};

    use super::HeldAlbum;

    const TOKEN: &str = "plex-token-xyz";
    const SITE: &str = "merge_test";
    const MUSIC_SECTION: &str = "7";
    const TITLE: &str = "Animals";
    const ARTIST: &str = "Pink Floyd";
    const CIDER_ROOT: &str = "/music";
    const PLEX_LOCATION: &str = "/Music";
    const TIMEOUT: Duration = Duration::from_secs(10);

    #[tokio::test]
    async fn two_plex_entries_whose_tracks_are_all_the_album_s_files_are_merged_into_the_larger() {
        let server = plex_with_locations(&[PLEX_LOCATION]).await;
        listed(&server, &["101", "102"]).await;
        holding(&server, "101", &[&plex_file("03 Sheep.flac")]).await;
        holding(
            &server,
            "102",
            &[&plex_file("01 Dogs.flac"), &plex_file("02 Pigs.flac")],
        )
        .await;
        merges(&server, 200).await;

        client(&server)
            .merge_split_albums(&[animals()], TIMEOUT, SITE)
            .await;

        assert_eq!(
            vec![
                "GET /library/sections".to_owned(),
                format!("GET /library/sections/{MUSIC_SECTION}/search?title={TITLE}&type=9"),
                "GET /library/metadata/101/children".to_owned(),
                "GET /library/metadata/102/children".to_owned(),
                "PUT /library/metadata/102/merge?ids=101".to_owned(),
            ],
            received(&server).await,
            "the entry with the most tracks keeps the other merged into it",
        );
    }

    #[tokio::test]
    async fn a_plex_entry_holding_a_file_of_another_album_is_never_merged() {
        let server = plex_with_locations(&[PLEX_LOCATION]).await;
        listed(&server, &["101", "102", "103"]).await;
        holding(
            &server,
            "101",
            &[&plex_file("01 Dogs.flac"), &plex_file("02 Pigs.flac")],
        )
        .await;
        holding(&server, "102", &[&plex_file("03 Sheep.flac")]).await;
        holding(
            &server,
            "103",
            &[
                &plex_file("03 Sheep.flac"),
                &format!("{PLEX_LOCATION}/Pink Floyd/Animals (Deluxe)/04 Bonus.flac"),
            ],
        )
        .await;
        merges(&server, 200).await;

        client(&server)
            .merge_split_albums(&[animals()], TIMEOUT, SITE)
            .await;

        assert_eq!(
            Some(&"PUT /library/metadata/101/merge?ids=102".to_owned()),
            received(&server).await.last(),
            "the entry holding a file cider records on no track of the album stays apart",
        );
    }

    #[tokio::test]
    async fn a_single_plex_entry_sends_no_merge() {
        let server = plex_with_locations(&[PLEX_LOCATION]).await;
        listed(&server, &["101"]).await;
        holding(
            &server,
            "101",
            &[
                &plex_file("01 Dogs.flac"),
                &plex_file("02 Pigs.flac"),
                &plex_file("03 Sheep.flac"),
            ],
        )
        .await;
        merges(&server, 200).await;

        client(&server)
            .merge_split_albums(&[animals()], TIMEOUT, SITE)
            .await;

        assert_eq!(
            vec![
                "GET /library/sections".to_owned(),
                format!("GET /library/sections/{MUSIC_SECTION}/search?title={TITLE}&type=9"),
                "GET /library/metadata/101/children".to_owned(),
            ],
            received(&server).await,
            "an album Plex shows once is read and left as it is",
        );
    }

    #[tokio::test]
    async fn plex_paths_map_to_cider_paths_through_the_section_locations() {
        let server = plex_with_locations(&["/srv/other", "/data/Music"]).await;
        listed(&server, &["101", "102", "103"]).await;
        holding(
            &server,
            "101",
            &["/data/Music/Pink Floyd/Animals/01 Dogs.flac"],
        )
        .await;
        holding(
            &server,
            "102",
            &[
                "/data/Music/Pink Floyd/Animals/02 Pigs.flac",
                "/data/Music/Pink Floyd/Animals/03 Sheep.flac",
            ],
        )
        .await;
        holding(
            &server,
            "103",
            &["/elsewhere/Pink Floyd/Animals/01 Dogs.flac"],
        )
        .await;
        merges(&server, 200).await;
        let album = HeldAlbum::new(
            TITLE.to_owned(),
            ARTIST.to_owned(),
            &[
                "/mnt/library/music/Pink Floyd/Animals/01 Dogs.flac",
                "/mnt/library/music/Pink Floyd/Animals/02 Pigs.flac",
                "/mnt/library/music/Pink Floyd/Animals/03 Sheep.flac",
            ],
            &[
                PathBuf::from("/mnt/library"),
                PathBuf::from("/mnt/library/music"),
            ],
        );

        client(&server)
            .merge_split_albums(&[album], TIMEOUT, SITE)
            .await;

        assert_eq!(
            Some(&"PUT /library/metadata/102/merge?ids=101".to_owned()),
            received(&server).await.last(),
            "a Plex file maps to cider's when its path under a section location is the file's \
             path under its deepest root folder; a file under no location maps to none",
        );
    }

    #[tokio::test]
    async fn a_plex_entry_of_another_artist_is_never_looked_into() {
        let server = plex_with_locations(&[PLEX_LOCATION]).await;
        listed_by(
            &server,
            &[
                ("101", ARTIST),
                ("201", "Animals as Leaders"),
                ("102", ARTIST),
            ],
        )
        .await;
        holding(
            &server,
            "101",
            &[&plex_file("01 Dogs.flac"), &plex_file("02 Pigs.flac")],
        )
        .await;
        holding(&server, "102", &[&plex_file("03 Sheep.flac")]).await;
        merges(&server, 200).await;

        client(&server)
            .merge_split_albums(&[animals()], TIMEOUT, SITE)
            .await;

        assert_eq!(
            vec![
                "GET /library/sections".to_owned(),
                format!("GET /library/sections/{MUSIC_SECTION}/search?title={TITLE}&type=9"),
                "GET /library/metadata/101/children".to_owned(),
                "GET /library/metadata/102/children".to_owned(),
                "PUT /library/metadata/101/merge?ids=102".to_owned(),
            ],
            received(&server).await,
            "an entry whose artist is not the album's costs no track listing and is never merged",
        );
    }

    #[tokio::test]
    async fn a_plex_entry_whose_track_lists_no_file_is_never_merged() {
        let server = plex_with_locations(&[PLEX_LOCATION]).await;
        listed(&server, &["101", "102", "103", "104"]).await;
        holding(
            &server,
            "101",
            &[&plex_file("01 Dogs.flac"), &plex_file("02 Pigs.flac")],
        )
        .await;
        holding(&server, "102", &[&plex_file("03 Sheep.flac")]).await;
        listing(&server, "103", vec![json!({ "Media": [{ "Part": [{}] }] })]).await;
        listing(&server, "104", vec![json!({ "type": "track" })]).await;
        merges(&server, 200).await;

        client(&server)
            .merge_split_albums(&[animals()], TIMEOUT, SITE)
            .await;

        assert_eq!(
            Some(&"PUT /library/metadata/101/merge?ids=102".to_owned()),
            received(&server).await.last(),
            "an entry with a track that names no file cannot be shown to hold the album's files",
        );
    }

    #[tokio::test]
    async fn a_plex_client_with_no_music_section_sends_nothing() {
        let server = plex_with_locations(&[PLEX_LOCATION]).await;
        let plex = PlexClient::create(
            PlexConfig::new(
                BaseUrl::parse(&server.uri()).expect("server uri"),
                SecretString::new(TOKEN),
                PlexSections::default(),
                test_util::open_egress(),
            ),
            test_util::roomy_bucket(),
            RetryPolicy::default(),
        )
        .expect("client build");

        plex.merge_split_albums(&[animals()], TIMEOUT, SITE).await;

        assert_eq!(
            Vec::<String>::new(),
            received(&server).await,
            "with no music section there is nothing to look in",
        );
    }

    fn animals() -> HeldAlbum {
        HeldAlbum::new(
            TITLE.to_owned(),
            ARTIST.to_owned(),
            &[
                cider_file("01 Dogs.flac"),
                cider_file("02 Pigs.flac"),
                cider_file("03 Sheep.flac"),
            ],
            &[PathBuf::from(CIDER_ROOT)],
        )
    }

    fn cider_file(name: &str) -> String {
        format!("{CIDER_ROOT}/Pink Floyd/{TITLE}/{name}")
    }

    fn plex_file(name: &str) -> String {
        format!("{PLEX_LOCATION}/Pink Floyd/{TITLE}/{name}")
    }

    fn client(server: &MockServer) -> PlexClient {
        PlexClient::create(
            PlexConfig::new(
                BaseUrl::parse(&server.uri()).expect("server uri"),
                SecretString::new(TOKEN),
                PlexSections {
                    movies: None,
                    series: None,
                    music: Some(MUSIC_SECTION.to_owned()),
                },
                test_util::open_egress(),
            ),
            test_util::roomy_bucket(),
            test_util::fast_retry(1),
        )
        .expect("client build")
    }

    async fn plex_with_locations(locations: &[&str]) -> MockServer {
        let server = MockServer::start().await;
        let locations: Vec<_> = locations
            .iter()
            .enumerate()
            .map(|(id, location)| json!({ "id": id, "path": location }))
            .collect();
        Mock::given(method("GET"))
            .and(path("/library/sections"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "MediaContainer": {
                    "size": 2,
                    "Directory": [
                        { "key": "1", "title": "Movies", "type": "movie",
                          "Location": [{ "id": 9, "path": "/Movies" }] },
                        { "key": MUSIC_SECTION, "title": "Music", "type": "artist",
                          "Location": locations }
                    ]
                }
            })))
            .mount(&server)
            .await;
        server
    }

    async fn listed(server: &MockServer, keys: &[&str]) {
        let by_the_artist: Vec<_> = keys.iter().map(|key| (*key, ARTIST)).collect();
        listed_by(server, &by_the_artist).await;
    }

    async fn listed_by(server: &MockServer, entries: &[(&str, &str)]) {
        let entries: Vec<_> = entries
            .iter()
            .map(|(key, artist)| {
                json!({ "ratingKey": key, "type": "album", "title": TITLE, "parentTitle": artist })
            })
            .collect();
        Mock::given(method("GET"))
            .and(path(format!("/library/sections/{MUSIC_SECTION}/search")))
            .and(query_param("type", "9"))
            .and(query_param("title", TITLE))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "MediaContainer": { "size": entries.len(), "Metadata": entries }
            })))
            .mount(server)
            .await;
    }

    async fn holding(server: &MockServer, key: &str, files: &[&str]) {
        let tracks: Vec<_> = files
            .iter()
            .map(|file| json!({ "type": "track", "Media": [{ "Part": [{ "file": file }] }] }))
            .collect();
        listing(server, key, tracks).await;
    }

    async fn listing(server: &MockServer, key: &str, tracks: Vec<Value>) {
        Mock::given(method("GET"))
            .and(path(format!("/library/metadata/{key}/children")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "MediaContainer": { "size": tracks.len(), "Metadata": tracks }
            })))
            .mount(server)
            .await;
    }

    async fn merges(server: &MockServer, status: u16) {
        Mock::given(method("PUT"))
            .respond_with(ResponseTemplate::new(status))
            .mount(server)
            .await;
    }

    // Each request as `METHOD path?query`, its query pairs sorted, the token left out.
    async fn received(server: &MockServer) -> Vec<String> {
        server
            .received_requests()
            .await
            .expect("request recording is on")
            .iter()
            .map(|request| {
                let mut pairs: Vec<String> = request
                    .url
                    .query_pairs()
                    .filter(|(name, value)| {
                        assert!(name != "X-Plex-Token" || value == TOKEN, "the token rides");
                        name != "X-Plex-Token"
                    })
                    .map(|(name, value)| format!("{name}={value}"))
                    .collect();
                pairs.sort();
                let query = if pairs.is_empty() {
                    String::new()
                } else {
                    format!("?{}", pairs.join("&"))
                };
                format!("{} {}{query}", request.method, request.url.path())
            })
            .collect()
    }
}
