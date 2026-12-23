#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use super::{
    AlbumGrabbed, AlbumImported, AlbumImportedPartial, CleanedEpisode, CleanedMovie,
    EpisodeFilePayload, EpisodeGrabbed, EpisodeImportConflict, EpisodeImported, EpisodeUpgraded,
    Event, FilePayload, IndexerFailed, MediaCleaned, MediaGrabbed, MediaImportConflict,
    MediaImported, MediaUpgraded, MissingTrack, RequestApproved, RequestCompleted, RequestCreated,
    RequestDeclined, TYPE_INDEXER_FAILED, TYPE_MEDIA_CLEANED, TYPE_MEDIA_GRABBED,
    TYPE_MEDIA_IMPORT_CONFLICT, TYPE_MEDIA_IMPORTED, TYPE_MEDIA_UPGRADED, TYPE_REQUEST_APPROVED,
    TYPE_REQUEST_COMPLETED, TYPE_REQUEST_CREATED, TYPE_REQUEST_DECLINED, TrackImportConflict,
    TrackPayload,
};
use cider_core::{MediaType, QualityTier, TmdbId};
use serde::Serialize;
use serde_json::Value;

fn tmdb() -> TmdbId {
    TmdbId::try_from(550_i64).expect("valid tmdb id")
}

fn imported() -> Event {
    Event::MediaImported(MediaImported {
        movie_id: 42,
        tmdb_id: tmdb(),
        title: "Fight Club".to_owned(),
        year: Some(1999),
        file: FilePayload::new(
            "/library/Fight Club (1999)/Fight Club (1999) Bluray-1080p.mkv".to_owned(),
            12_345_678_901,
            QualityTier::BluRay1080p,
        ),
    })
}

#[test]
fn media_cleaned_event_type_and_subject() {
    let event = |mode: &str| {
        Event::MediaCleaned(MediaCleaned {
            date: "2026-07-06".to_owned(),
            mode: mode.to_owned(),
            movies: Vec::new(),
            episodes: Vec::new(),
            skipped: 0,
            reason: None,
        })
    };
    assert_eq!(TYPE_MEDIA_CLEANED, event("report").event_type());
    assert_eq!("cleanup/2026-07-06", event("execute").subject());
}

#[test]
fn event_type_strings_match_adr_0014() {
    assert_eq!(TYPE_MEDIA_IMPORTED, imported().event_type());
    assert_eq!(
        TYPE_MEDIA_GRABBED,
        Event::MediaGrabbed(MediaGrabbed {
            movie_id: 1,
            tmdb_id: tmdb(),
            title: "t".to_owned(),
            year: None,
            release_name: "r".to_owned(),
            quality: QualityTier::WebDl1080p,
        })
        .event_type(),
    );
    assert_eq!(
        TYPE_MEDIA_UPGRADED,
        Event::MediaUpgraded(MediaUpgraded {
            movie_id: 1,
            tmdb_id: tmdb(),
            title: "t".to_owned(),
            year: None,
            file: FilePayload::new("p".to_owned(), 1, QualityTier::BluRay1080p),
            previous_quality: QualityTier::WebDl720p,
        })
        .event_type(),
    );
    assert_eq!(
        TYPE_MEDIA_IMPORT_CONFLICT,
        Event::MediaImportConflict(MediaImportConflict {
            movie_id: 1,
            tmdb_id: tmdb(),
            title: "t".to_owned(),
            source_path: "s".to_owned(),
            destination_path: "d".to_owned(),
        })
        .event_type(),
    );
    assert_eq!(
        TYPE_INDEXER_FAILED,
        Event::IndexerFailed(IndexerFailed {
            indexer: "nzbgeek".to_owned(),
            reason: "timeout".to_owned(),
        })
        .event_type(),
    );
    assert_eq!(
        TYPE_REQUEST_CREATED,
        Event::RequestCreated(RequestCreated {
            request_id: 7,
            tmdb_id: Some(tmdb()),
            title: "t".to_owned(),
            media_type: MediaType::Movies,
            requested_by: "alice".to_owned(),
        })
        .event_type(),
    );
    assert_eq!(
        TYPE_REQUEST_APPROVED,
        Event::RequestApproved(RequestApproved {
            request_id: 7,
            tmdb_id: Some(tmdb()),
            title: "t".to_owned(),
            media_type: MediaType::Movies,
            approved_by: "auto".to_owned(),
        })
        .event_type(),
    );
    assert_eq!(
        TYPE_REQUEST_DECLINED,
        Event::RequestDeclined(RequestDeclined {
            request_id: 7,
            tmdb_id: None,
            title: "t".to_owned(),
            media_type: MediaType::Tv,
            declined_by: "admin".to_owned(),
            reason: Some("out of scope".to_owned()),
        })
        .event_type(),
    );
    assert_eq!(
        TYPE_REQUEST_COMPLETED,
        Event::RequestCompleted(RequestCompleted {
            request_id: 7,
            tmdb_id: Some(tmdb()),
            title: "t".to_owned(),
            media_type: MediaType::Movies,
        })
        .event_type(),
    );
}

#[test]
fn subject_is_entity_scoped() {
    assert_eq!("movie/42", imported().subject());
    assert_eq!(
        "indexer/nzbgeek",
        Event::IndexerFailed(IndexerFailed {
            indexer: "nzbgeek".to_owned(),
            reason: "x".to_owned(),
        })
        .subject(),
    );
    assert_eq!(
        "request/7",
        Event::RequestCreated(RequestCreated {
            request_id: 7,
            tmdb_id: Some(tmdb()),
            title: "t".to_owned(),
            media_type: MediaType::Movies,
            requested_by: "alice".to_owned(),
        })
        .subject(),
    );
    assert_eq!(
        "request/9",
        Event::RequestCompleted(RequestCompleted {
            request_id: 9,
            tmdb_id: None,
            title: "t".to_owned(),
            media_type: MediaType::Tv,
        })
        .subject(),
    );
}

#[test]
fn data_serializes_payload_fields() {
    let data = imported().data().expect("serialize data");
    assert_eq!(42, data["movie_id"].as_i64().expect("movie_id"));
    assert_eq!(550, data["tmdb_id"].as_i64().expect("tmdb_id"));
    assert_eq!("Fight Club", data["title"].as_str().expect("title"));
    assert_eq!(1999, data["year"].as_i64().expect("year"));
    assert_eq!(
        12_345_678_901_u64,
        data["file"]["size_bytes"].as_u64().expect("size_bytes"),
    );
}

struct Case {
    data: Value,
    event: Event,
}

fn case<T>(payload: T, wrap: fn(T) -> Event) -> Case
where
    T: Serialize,
{
    Case {
        data: serde_json::to_value(&payload).expect("payload serializes"),
        event: wrap(payload),
    }
}

fn movie_cases() -> Vec<Case> {
    let file = FilePayload::new("p".to_owned(), 1, QualityTier::BluRay1080p);
    vec![
        case(
            MediaGrabbed {
                movie_id: 1,
                tmdb_id: tmdb(),
                title: "t".to_owned(),
                year: Some(1999),
                release_name: "r".to_owned(),
                quality: QualityTier::WebDl1080p,
            },
            Event::MediaGrabbed,
        ),
        case(
            MediaImported {
                movie_id: 1,
                tmdb_id: tmdb(),
                title: "t".to_owned(),
                year: None,
                file: file.clone(),
            },
            Event::MediaImported,
        ),
        case(
            MediaUpgraded {
                movie_id: 1,
                tmdb_id: tmdb(),
                title: "t".to_owned(),
                year: Some(1999),
                file,
                previous_quality: QualityTier::WebDl720p,
            },
            Event::MediaUpgraded,
        ),
        case(
            MediaImportConflict {
                movie_id: 1,
                tmdb_id: tmdb(),
                title: "t".to_owned(),
                source_path: "s".to_owned(),
                destination_path: "d".to_owned(),
            },
            Event::MediaImportConflict,
        ),
    ]
}

fn episode_cases() -> Vec<Case> {
    let file = EpisodeFilePayload::new("e".to_owned(), 2, Some(QualityTier::WebDl720p));
    vec![
        case(
            EpisodeGrabbed {
                series_id: 2,
                series_title: "s".to_owned(),
                season: 1,
                episodes: vec![3, 4],
                release_name: "r".to_owned(),
                quality: None,
            },
            Event::EpisodeGrabbed,
        ),
        case(
            EpisodeImported {
                series_id: 2,
                series_title: "s".to_owned(),
                season: 1,
                episodes: vec![3],
                file: file.clone(),
            },
            Event::EpisodeImported,
        ),
        case(
            EpisodeUpgraded {
                series_id: 2,
                series_title: "s".to_owned(),
                season: 1,
                episodes: vec![3],
                file,
                previous_quality: Some(QualityTier::Sdtv),
            },
            Event::EpisodeUpgraded,
        ),
        case(
            EpisodeImportConflict {
                series_id: 2,
                series_title: "s".to_owned(),
                season: 1,
                episodes: vec![3],
                source_path: "s".to_owned(),
                destination_path: "d".to_owned(),
            },
            Event::EpisodeImportConflict,
        ),
    ]
}

fn album_cases() -> Vec<Case> {
    let track = TrackPayload::new(
        1,
        2,
        "t".to_owned(),
        Some("a".to_owned()),
        "f".to_owned(),
        3,
        Some(QualityTier::Flac),
    );
    let album_grabbed = AlbumGrabbed {
        album_id: 5,
        album: "a".to_owned(),
        artist_id: 6,
        artist: "b".to_owned(),
        release_group_mbid: Some("rg".to_owned()),
        release_name: "r".to_owned(),
        quality: Some(QualityTier::Flac),
    };
    let album_imported = AlbumImported {
        album_id: 5,
        album: "a".to_owned(),
        artist_id: 6,
        artist: "b".to_owned(),
        release_group_mbid: None,
        compilation: true,
        tracks: vec![track.clone()],
    };
    let album_imported_partial = AlbumImportedPartial {
        album_id: 5,
        album: "a".to_owned(),
        artist_id: 6,
        artist: "b".to_owned(),
        release_group_mbid: Some("rg".to_owned()),
        compilation: false,
        tracks: vec![track],
        missing: vec![MissingTrack {
            disc: 1,
            track: 3,
            title: "m".to_owned(),
        }],
    };
    let track_import_conflict = TrackImportConflict {
        album_id: 5,
        album: "a".to_owned(),
        release_group_mbid: Some("rg".to_owned()),
        source_path: "s".to_owned(),
        destination_path: "d".to_owned(),
    };
    vec![
        case(album_grabbed, Event::AlbumGrabbed),
        case(album_imported, Event::AlbumImported),
        case(album_imported_partial, Event::AlbumImportedPartial),
        case(track_import_conflict, Event::TrackImportConflict),
    ]
}

fn request_cases() -> Vec<Case> {
    vec![
        case(
            RequestCreated {
                request_id: 7,
                tmdb_id: Some(tmdb()),
                title: "t".to_owned(),
                media_type: MediaType::Movies,
                requested_by: "u".to_owned(),
            },
            Event::RequestCreated,
        ),
        case(
            RequestApproved {
                request_id: 7,
                tmdb_id: None,
                title: "t".to_owned(),
                media_type: MediaType::Tv,
                approved_by: "auto".to_owned(),
            },
            Event::RequestApproved,
        ),
        case(
            RequestDeclined {
                request_id: 7,
                tmdb_id: Some(tmdb()),
                title: "t".to_owned(),
                media_type: MediaType::Movies,
                declined_by: "admin".to_owned(),
                reason: Some("no".to_owned()),
            },
            Event::RequestDeclined,
        ),
        case(
            RequestCompleted {
                request_id: 7,
                tmdb_id: Some(tmdb()),
                title: "t".to_owned(),
                media_type: MediaType::Movies,
            },
            Event::RequestCompleted,
        ),
    ]
}

fn operational_cases() -> Vec<Case> {
    vec![
        case(
            IndexerFailed {
                indexer: "i".to_owned(),
                reason: "x".to_owned(),
            },
            Event::IndexerFailed,
        ),
        case(
            MediaCleaned {
                date: "2026-07-06".to_owned(),
                mode: "execute".to_owned(),
                movies: vec![CleanedMovie {
                    movie_id: 1,
                    title: "t".to_owned(),
                    bytes: 9,
                }],
                episodes: vec![CleanedEpisode {
                    series_id: 2,
                    series_title: "s".to_owned(),
                    season: 1,
                    episode: 3,
                    file_deleted: true,
                    bytes: 8,
                }],
                skipped: 1,
                reason: None,
            },
            Event::MediaCleaned,
        ),
    ]
}

#[test]
fn each_event_data_is_its_payload_as_json() {
    let cases: Vec<Case> = [
        movie_cases(),
        episode_cases(),
        album_cases(),
        request_cases(),
        operational_cases(),
    ]
    .into_iter()
    .flatten()
    .collect();

    assert_eq!(18, cases.len(), "one case per event variant");
    assert_eq!(
        cases
            .iter()
            .map(|case| case.data.clone())
            .collect::<Vec<_>>(),
        cases
            .iter()
            .map(|case| case.event.data().expect("data serializes"))
            .collect::<Vec<_>>(),
        "every event's data is its payload serialized as it is",
    );
}

mod music {
    use super::super::{
        AlbumGrabbed, AlbumImported, AlbumImportedPartial, Event, MissingTrack,
        TYPE_ALBUM_IMPORTED_PARTIAL, TYPE_MEDIA_GRABBED, TYPE_MEDIA_IMPORTED, TrackImportConflict,
        TrackPayload,
    };
    use crate::glob::matches as glob_matches;
    use cider_core::QualityTier;

    const RG: &str = "89ad4ac3-39f7-470e-963a-56509c546377";

    fn track(disc: u16, track: u16, quality: Option<QualityTier>) -> TrackPayload {
        TrackPayload::new(
            disc,
            track,
            format!("Track {track}"),
            None,
            format!("/music/Artist/Album (2020)/{disc:02}-{track:02} - Track {track}.flac"),
            41_000_000,
            quality,
        )
    }

    fn album_imported(release_group: Option<&str>) -> Event {
        Event::AlbumImported(AlbumImported {
            album_id: 7,
            album: "OK Computer".to_owned(),
            artist_id: 3,
            artist: "Radiohead".to_owned(),
            release_group_mbid: release_group.map(str::to_owned),
            compilation: false,
            tracks: vec![track(1, 1, Some(QualityTier::Flac)), track(1, 2, None)],
        })
    }

    #[test]
    fn album_grabbed_is_a_media_grab_scoped_to_the_album() {
        let grabbed = Event::AlbumGrabbed(AlbumGrabbed {
            album_id: 7,
            album: "OK Computer".to_owned(),
            artist_id: 3,
            artist: "Radiohead".to_owned(),
            release_group_mbid: Some(RG.to_owned()),
            release_name: "Radiohead - OK Computer (1997) [FLAC]".to_owned(),
            quality: Some(QualityTier::Flac),
        });
        assert_eq!(
            (
                TYPE_MEDIA_GRABBED,
                format!("mb_id:{RG}"),
                serde_json::json!({
                    "album_id": 7,
                    "album": "OK Computer",
                    "artist_id": 3,
                    "artist": "Radiohead",
                    "release_group_mbid": RG,
                    "release_name": "Radiohead - OK Computer (1997) [FLAC]",
                    "quality": "Flac",
                }),
            ),
            (
                grabbed.event_type(),
                grabbed.subject(),
                grabbed.data().expect("data serializes"),
            ),
        );
    }

    #[test]
    fn an_album_grab_of_no_known_tier_serializes_quality_null() {
        let grabbed = Event::AlbumGrabbed(AlbumGrabbed {
            album_id: 7,
            album: "OK Computer".to_owned(),
            artist_id: 3,
            artist: "Radiohead".to_owned(),
            release_group_mbid: Some(RG.to_owned()),
            release_name: "Radiohead - OK Computer (1997)".to_owned(),
            quality: None,
        });
        assert!(
            grabbed.data().expect("data serializes")["quality"].is_null(),
            "an unclassified grab serializes quality: null",
        );
    }

    #[test]
    fn album_imported_reuses_the_media_imported_cloudevent_type() {
        assert_eq!(TYPE_MEDIA_IMPORTED, album_imported(Some(RG)).event_type());
    }

    #[test]
    fn album_subject_is_exactly_mb_id_colon_uuid() {
        // The external enhance-album.sh subscriber matches this exact string.
        assert_eq!(format!("mb_id:{RG}"), album_imported(Some(RG)).subject());
    }

    #[test]
    fn album_subject_with_no_release_group_is_bare_prefix() {
        assert_eq!("mb_id:", album_imported(None).subject());
    }

    #[test]
    fn music_glob_filter_matches_the_album_subject_family() {
        // A subscriber filters on event TYPE (cider.media.*), and may inspect
        // the subject. Assert the media-family glob the album event reuses
        // matches its type, and an `mb_id:*` subject glob matches the subject.
        let event = album_imported(Some(RG));
        assert!(
            glob_matches("cider.media.*", event.event_type()),
            "the album import reuses the cider.media.* type family",
        );
        assert!(
            glob_matches("mb_id:*", &event.subject()),
            "an mb_id:* subject glob matches the album subject",
        );
        assert!(
            glob_matches(&format!("mb_id:{RG}"), &event.subject()),
            "the exact subject matches with no wildcard",
        );
    }

    #[test]
    fn track_with_no_quality_serializes_quality_null_without_panic() {
        // track_files.quality is Option<QualityTier>; a None must serialize as
        // JSON null, never an invented "Unknown".
        let data = album_imported(Some(RG))
            .data()
            .expect("serialize album data");
        let tracks = data["tracks"].as_array().expect("tracks array");
        assert_eq!(2, tracks.len());
        assert_eq!(
            "Flac",
            tracks[0]["quality"].as_str().expect("track 1 quality")
        );
        assert!(
            tracks[1]["quality"].is_null(),
            "an unclassified track serializes quality: null",
        );
    }

    #[test]
    fn album_data_carries_album_artist_and_tracks() {
        let data = album_imported(Some(RG)).data().expect("data");
        assert_eq!("OK Computer", data["album"].as_str().expect("album"));
        assert_eq!("Radiohead", data["artist"].as_str().expect("artist"));
        assert_eq!(RG, data["release_group_mbid"].as_str().expect("rg"));
        assert!(!data["compilation"].as_bool().expect("compilation"));
        assert_eq!(2, data["tracks"].as_array().expect("tracks").len());
    }

    #[test]
    fn partial_import_uses_its_own_type_and_lists_missing() {
        let partial = Event::AlbumImportedPartial(AlbumImportedPartial {
            album_id: 7,
            album: "OK Computer".to_owned(),
            artist_id: 3,
            artist: "Radiohead".to_owned(),
            release_group_mbid: Some(RG.to_owned()),
            compilation: false,
            tracks: vec![track(1, 1, Some(QualityTier::Flac))],
            missing: vec![MissingTrack {
                disc: 1,
                track: 2,
                title: "Paranoid Android".to_owned(),
            }],
        });
        assert_eq!(TYPE_ALBUM_IMPORTED_PARTIAL, partial.event_type());
        assert_ne!(
            TYPE_MEDIA_IMPORTED,
            partial.event_type(),
            "a partial import is NOT the full imported type",
        );
        assert_eq!(format!("mb_id:{RG}"), partial.subject());
        let data = partial.data().expect("partial data");
        let missing = data["missing"].as_array().expect("missing array");
        assert_eq!(1, missing.len());
        assert_eq!(
            2,
            missing[0]["track"].as_i64().expect("missing track number")
        );
        assert_eq!(
            "Paranoid Android",
            missing[0]["title"].as_str().expect("missing title"),
        );
    }

    #[test]
    fn compilation_album_marks_the_flag_and_per_track_artist() {
        let comp = Event::AlbumImported(AlbumImported {
            album_id: 9,
            album: "Now That's Music 1".to_owned(),
            artist_id: 1,
            artist: "Various Artists".to_owned(),
            release_group_mbid: Some(RG.to_owned()),
            compilation: true,
            tracks: vec![TrackPayload::new(
                1,
                1,
                "A Hit".to_owned(),
                Some("Some Band".to_owned()),
                "/music/Compilations/Now (2020)/01-01 - Some Band - A Hit.flac".to_owned(),
                1_000,
                Some(QualityTier::Flac),
            )],
        });
        let data = comp.data().expect("data");
        assert!(data["compilation"].as_bool().expect("compilation flag"));
        assert_eq!(
            "Some Band",
            data["tracks"][0]["artist"]
                .as_str()
                .expect("per-track artist"),
            "a compilation carries the per-track artist in the payload",
        );
    }

    #[test]
    fn track_conflict_reuses_the_conflict_type_and_album_subject() {
        use super::super::TYPE_MEDIA_IMPORT_CONFLICT;
        let conflict = Event::TrackImportConflict(TrackImportConflict {
            album_id: 7,
            album: "OK Computer".to_owned(),
            release_group_mbid: Some(RG.to_owned()),
            source_path: "/dl/06.flac".to_owned(),
            destination_path: "/music/Radiohead/OK Computer (1997)/01-06 - X.flac".to_owned(),
        });
        assert_eq!(TYPE_MEDIA_IMPORT_CONFLICT, conflict.event_type());
        assert_eq!(format!("mb_id:{RG}"), conflict.subject());
    }
}

mod tv {
    use super::super::{
        EpisodeFilePayload, EpisodeGrabbed, EpisodeImportConflict, EpisodeImported,
        EpisodeUpgraded, Event, TYPE_MEDIA_GRABBED, TYPE_MEDIA_IMPORT_CONFLICT,
        TYPE_MEDIA_IMPORTED, TYPE_MEDIA_UPGRADED,
    };
    use cider_core::QualityTier;

    fn episode_imported(episodes: Vec<u16>) -> Event {
        Event::EpisodeImported(EpisodeImported {
            series_id: 7,
            series_title: "Breaking Bad".to_owned(),
            season: 3,
            episodes,
            file: EpisodeFilePayload::new(
                "/tv/Breaking Bad/Season 03/Breaking Bad - S03E07.mkv".to_owned(),
                9_001,
                Some(QualityTier::WebDl1080p),
            ),
        })
    }

    #[test]
    fn episode_events_reuse_the_media_cloudevent_types() {
        assert_eq!(TYPE_MEDIA_IMPORTED, episode_imported(vec![7]).event_type());
        assert_eq!(
            TYPE_MEDIA_UPGRADED,
            Event::EpisodeUpgraded(EpisodeUpgraded {
                series_id: 7,
                series_title: "S".to_owned(),
                season: 1,
                episodes: vec![1],
                file: EpisodeFilePayload::new("p".to_owned(), 1, None),
                previous_quality: Some(QualityTier::WebDl720p),
            })
            .event_type(),
        );
        assert_eq!(
            TYPE_MEDIA_IMPORT_CONFLICT,
            Event::EpisodeImportConflict(EpisodeImportConflict {
                series_id: 7,
                series_title: "S".to_owned(),
                season: 1,
                episodes: vec![1],
                source_path: "s".to_owned(),
                destination_path: "d".to_owned(),
            })
            .event_type(),
        );
    }

    fn episode_grabbed(episodes: Vec<u16>) -> Event {
        Event::EpisodeGrabbed(EpisodeGrabbed {
            series_id: 7,
            series_title: "Breaking Bad".to_owned(),
            season: 3,
            episodes,
            release_name: "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GROUP".to_owned(),
            quality: Some(QualityTier::WebDl1080p),
        })
    }

    #[test]
    fn episode_grabbed_reuses_the_media_grabbed_cloudevent_type() {
        assert_eq!(TYPE_MEDIA_GRABBED, episode_grabbed(vec![7]).event_type());
    }

    #[test]
    fn episode_grabbed_subject_is_series_scoped() {
        assert_eq!("series/7/S03E07", episode_grabbed(vec![7]).subject());
        assert_eq!("series/7/S03E07-E08", episode_grabbed(vec![7, 8]).subject(),);
    }

    #[test]
    fn episode_grabbed_data_serializes_the_tv_scope() {
        let data = episode_grabbed(vec![7]).data().expect("data");
        assert_eq!(7, data["series_id"].as_i64().expect("series_id"));
        assert_eq!(3, data["season"].as_i64().expect("season"));
        assert_eq!(
            "Breaking.Bad.S03E07.1080p.WEB-DL.x264-GROUP",
            data["release_name"].as_str().expect("release_name"),
        );
        assert_eq!("WebDl1080p", data["quality"].as_str().expect("quality"));
    }

    #[test]
    fn single_episode_subject_is_series_id_sxxeyy() {
        assert_eq!("series/7/S03E07", episode_imported(vec![7]).subject());
    }

    #[test]
    fn multi_episode_subject_appends_each_episode() {
        assert_eq!(
            "series/7/S03E07-E08-E09",
            episode_imported(vec![7, 8, 9]).subject(),
        );
    }

    #[test]
    fn special_subject_uses_season_zero() {
        let special = Event::EpisodeImported(EpisodeImported {
            series_id: 7,
            series_title: "S".to_owned(),
            season: 0,
            episodes: vec![1],
            file: EpisodeFilePayload::new("p".to_owned(), 1, None),
        });
        assert_eq!("series/7/S00E01", special.subject());
    }

    #[test]
    fn episode_data_serializes_the_tv_scope() {
        let data = episode_imported(vec![7, 8]).data().expect("data");
        assert_eq!(7, data["series_id"].as_i64().expect("series_id"));
        assert_eq!(3, data["season"].as_i64().expect("season"));
        assert_eq!(
            vec![7_i64, 8],
            data["episodes"]
                .as_array()
                .expect("episodes")
                .iter()
                .map(|v| v.as_i64().expect("number"))
                .collect::<Vec<_>>(),
        );
        assert_eq!(
            "WebDl1080p",
            data["file"]["quality"].as_str().expect("quality"),
        );
    }

    #[test]
    fn an_upgrade_serializes_both_tiers_by_their_names() {
        let data = Event::EpisodeUpgraded(EpisodeUpgraded {
            series_id: 7,
            series_title: "S".to_owned(),
            season: 1,
            episodes: vec![1],
            file: EpisodeFilePayload::new("p".to_owned(), 1, Some(QualityTier::WebDl1080p)),
            previous_quality: Some(QualityTier::WebDl720p),
        })
        .data()
        .expect("data");
        assert_eq!(
            (
                serde_json::json!("WebDl1080p"),
                serde_json::json!("WebDl720p"),
            ),
            (
                data["file"]["quality"].clone(),
                data["previous_quality"].clone()
            ),
        );
    }

    #[test]
    fn episode_payloads_of_no_known_tier_serialize_quality_null() {
        let grabbed = Event::EpisodeGrabbed(EpisodeGrabbed {
            series_id: 7,
            series_title: "Breaking Bad".to_owned(),
            season: 3,
            episodes: vec![7],
            release_name: "Breaking.Bad.S03E07.x264-GROUP".to_owned(),
            quality: None,
        })
        .data()
        .expect("grabbed data");
        let upgraded = Event::EpisodeUpgraded(EpisodeUpgraded {
            series_id: 7,
            series_title: "S".to_owned(),
            season: 1,
            episodes: vec![1],
            file: EpisodeFilePayload::new("p".to_owned(), 1, None),
            previous_quality: None,
        })
        .data()
        .expect("upgraded data");
        assert_eq!(
            (true, true, true),
            (
                grabbed["quality"].is_null(),
                upgraded["file"]["quality"].is_null(),
                upgraded["previous_quality"].is_null(),
            ),
            "an unclassified tier serializes as null, never as Unknown",
        );
    }
}
