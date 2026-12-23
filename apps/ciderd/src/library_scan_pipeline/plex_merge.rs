use cider_core::MediaType;
use cider_mediaserver::{DEFAULT_REFRESH_TIMEOUT, HeldAlbum, PlexClient};
use cider_storage::{Storage, StorageError};
use jiff::{SignedDuration, Timestamp};

const MERGE_SITE: &str = "split_album_merge";

// Plex scans the album's folder at its own pace after the refresh.
const SETTLE_DELAY: SignedDuration = SignedDuration::from_mins(10);

const MOVE_WINDOW: SignedDuration = SignedDuration::from_hours(7 * 24);

/// Ask Plex to merge the entries it shows split for every album whose newest
/// move into its folder lies between 7 days and 10 minutes before `now`. With
/// no Plex client nothing is read or asked.
///
/// # Errors
/// The storage failure that kept the albums from being read; Plex is not asked
/// then.
pub async fn merge_moved_albums(
    storage: &Storage,
    plex: Option<&PlexClient>,
    now: Timestamp,
) -> Result<(), StorageError> {
    let Some(plex) = plex else {
        return Ok(());
    };
    let moved = storage
        .activity_events()
        .albums_last_moved_between(now - MOVE_WINDOW, now - SETTLE_DELAY)
        .await?;
    if !moved.is_empty() {
        let albums = held_albums(storage, &moved).await?;
        plex.merge_split_albums(&albums, DEFAULT_REFRESH_TIMEOUT, MERGE_SITE)
            .await;
    }
    Ok(())
}

async fn held_albums(storage: &Storage, ids: &[i64]) -> Result<Vec<HeldAlbum>, StorageError> {
    let roots = storage.root_folders().paths_for(MediaType::Music).await?;
    let mut titles = storage.albums().titles_for(ids).await?;
    let mut albums = Vec::with_capacity(ids.len());
    for id in ids {
        // An album deleted since the read takes its events with it.
        if let Some(album) = titles.remove(id) {
            let files = storage.track_files().own_file_paths(*id).await?;
            albums.push(HeldAlbum::new(album.title, album.artist, &files, &roots));
        }
    }
    Ok(albums)
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use std::collections::BTreeSet;

    use cider_common::base_url::BaseUrl;
    use cider_common::config::SecretString;
    use cider_core::{MediaType, ProfileLanguage, QualityProfile, QualityTier, ReleaseType};
    use cider_http::test_util;
    use cider_mediaserver::{PlexClient, PlexConfig, PlexSections};
    use cider_storage::test_util::{TestStorage, at, storage};
    use cider_storage::{
        CopySettled, NewAlbum, NewArtist, NewQualityProfile, NewRootFolder, NewTrack, NewTrackFile,
        SettledUnit, Storage,
    };
    use cider_test_support::fault;
    use jiff::{SignedDuration, Timestamp};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::{MOVE_WINDOW, SETTLE_DELAY, merge_moved_albums};

    const ROOT: &str = "/music";
    const MUSIC_SECTION: &str = "7";

    #[tokio::test]
    async fn an_album_moved_less_than_the_settle_delay_ago_is_not_checked_yet() {
        let TestStorage { storage, dir: _db } = storage().await;
        let now = Timestamp::now();
        let artist = artist(&storage).await;
        for (title, moved_ago) in [
            ("Animals", SETTLE_DELAY + SignedDuration::from_mins(1)),
            ("Meddle", SETTLE_DELAY - SignedDuration::from_mins(1)),
            ("Ummagumma", MOVE_WINDOW + SignedDuration::from_mins(1)),
        ] {
            let album = album(&storage, artist, title).await;
            moved(&storage, album, title, now - moved_ago).await;
        }
        let server = plex().await;

        merge_moved_albums(&storage, Some(&client(&server)), now)
            .await
            .expect("the moved albums read");

        assert_eq!(
            vec!["Animals".to_owned()],
            searched_titles(&server).await,
            "only the album whose newest move settled and is inside the window is looked up",
        );
    }

    #[tokio::test]
    async fn no_plex_client_means_no_merge_pass_work() {
        let TestStorage { storage, dir: _db } = storage().await;
        fault::drop_table(&storage, "activity_event").await;
        let server = plex().await;

        let without_plex = merge_moved_albums(&storage, None, Timestamp::now()).await;
        let with_plex =
            merge_moved_albums(&storage, Some(&client(&server)), Timestamp::now()).await;

        assert_eq!(
            (true, true),
            (without_plex.is_ok(), with_plex.is_err()),
            "with no Plex client the pass reads nothing, so the broken store goes unread; \
             with one it reads and fails",
        );
    }

    #[tokio::test]
    async fn a_failed_read_of_the_moved_albums_is_one_warn() {
        let capture = crate::acquire::shared::test::capture();
        let TestStorage { storage, dir: _db } = storage().await;
        fault::drop_table(&storage, "activity_event").await;
        let server = plex().await;

        super::super::merge_split_plex_albums(&storage, Some(&client(&server))).await;

        assert!(
            capture.has_line_with(&[
                "WARN",
                "could not be read to merge their Plex entries",
                "error=",
            ]),
            "the review loop logs the failed read and goes on; log:\n{}",
            capture.text(),
        );
    }

    async fn artist(storage: &Storage) -> i64 {
        let folder = storage
            .root_folders()
            .create(&NewRootFolder {
                path: ROOT.to_owned(),
                media_type: MediaType::Music,
                created_at: at(1),
            })
            .await
            .expect("root folder");
        let profile = storage
            .quality_profiles()
            .create(&NewQualityProfile {
                profile: QualityProfile {
                    name: "Lossless".to_owned(),
                    media_type: MediaType::Music,
                    allowed: BTreeSet::from([QualityTier::Flac]),
                    preferred_order: vec![QualityTier::Flac],
                    upgrade_allowed: false,
                    cutoff: QualityTier::Flac,
                    language: ProfileLanguage::Any,
                },
                created_at: at(1),
            })
            .await
            .expect("profile");
        let metadata = storage
            .metadata_profiles()
            .list()
            .await
            .expect("metadata profiles")[0]
            .id;
        storage
            .artists()
            .create(&NewArtist {
                mb_id: None,
                name: "Pink Floyd".to_owned(),
                sort_name: "Pink Floyd".to_owned(),
                country: None,
                genres: Vec::new(),
                metadata_profile_id: metadata,
                quality_profile_id: profile.id,
                root_folder_id: folder.id,
                path: None,
                added_at: at(2),
            })
            .await
            .expect("artist")
            .id
    }

    async fn album(storage: &Storage, artist_id: i64, title: &str) -> i64 {
        let album = storage
            .albums()
            .create(&NewAlbum {
                artist_id,
                mb_id: None,
                title: title.to_owned(),
                release_type: ReleaseType::Album,
                released_at: None,
                monitored: true,
            })
            .await
            .expect("album")
            .id;
        let track = storage
            .tracks()
            .create(&NewTrack {
                album_id: album,
                mb_id: None,
                disc_number: 1,
                track_number: 1,
                title: "One".to_owned(),
                duration_ms: None,
            })
            .await
            .expect("track")
            .id;
        storage
            .track_files()
            .insert(&NewTrackFile {
                track_id: track,
                path: file_of(title),
                size_bytes: 1,
                quality: Some(QualityTier::Flac),
                parsed: None,
                imported_at: at(3),
                grab_id: None,
            })
            .await
            .expect("the file is recorded");
        album
    }

    async fn moved(storage: &Storage, album_id: i64, title: &str, at: Timestamp) {
        let settled = [CopySettled::Moved {
            from: format!("{ROOT}/Pink Floyd/{title} (1)/01 One.flac"),
            to: file_of(title),
        }];
        let recorded = storage
            .track_files()
            .record_settled(&SettledUnit {
                album_id,
                landed: &[],
                replacements: &[],
                relocations: &[],
                reassignments: &[],
                removals: &[],
                settled: &settled,
                monitors_album: false,
                at,
            })
            .await
            .expect("the move is recorded");
        assert!(recorded, "the move's event is written");
    }

    fn file_of(title: &str) -> String {
        format!("{ROOT}/Pink Floyd/{title}/01 One.flac")
    }

    // A Plex whose music section finds no album, so a pass only reads.
    async fn plex() -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/library/sections"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "MediaContainer": { "Directory": [
                    { "key": MUSIC_SECTION, "type": "artist",
                      "Location": [{ "id": 1, "path": "/Music" }] }
                ] }
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/library/sections/{MUSIC_SECTION}/search")))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "MediaContainer": { "size": 0 } })),
            )
            .mount(&server)
            .await;
        server
    }

    fn client(server: &MockServer) -> PlexClient {
        PlexClient::create(
            PlexConfig::new(
                BaseUrl::parse(&server.uri()).expect("server uri"),
                SecretString::new("plex-token"),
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
        .expect("plex client builds")
    }

    async fn searched_titles(server: &MockServer) -> Vec<String> {
        server
            .received_requests()
            .await
            .expect("request recording is on")
            .iter()
            .filter(|request| request.url.path().ends_with("/search"))
            .filter_map(|request| {
                request
                    .url
                    .query_pairs()
                    .find(|(name, _)| name == "title")
                    .map(|(_, title)| title.into_owned())
            })
            .collect()
    }
}
