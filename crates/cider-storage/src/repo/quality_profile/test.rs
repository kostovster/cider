#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use jiff::Timestamp;
use std::collections::{BTreeSet, HashMap};

use super::{NewQualityProfile, QualityProfileUpdate};
use crate::Storage;
use crate::error::StorageError;
use crate::repo::NewSeries;
use crate::repo::movie::NewMovie;
use crate::test_util::{self, Placement, TestStorage, at, storage};
use cider_core::{Language, MediaType, ProfileLanguage, QualityProfile, QualityTier};

fn profile(name: &str) -> QualityProfile {
    QualityProfile {
        name: name.to_owned(),
        media_type: MediaType::Movies,
        allowed: BTreeSet::from([QualityTier::WebDl1080p, QualityTier::WebDl720p]),
        preferred_order: vec![QualityTier::WebDl1080p, QualityTier::WebDl720p],
        upgrade_allowed: true,
        cutoff: QualityTier::WebDl1080p,
        language: ProfileLanguage::Any,
    }
}

fn sample(name: &str) -> NewQualityProfile {
    NewQualityProfile {
        profile: profile(name),
        created_at: at(100),
    }
}

async fn create_profile(storage: &Storage, name: &str, media_type: MediaType) -> i64 {
    let tier = if matches!(media_type, MediaType::Music) {
        QualityTier::Flac
    } else {
        QualityTier::WebDl1080p
    };
    test_util::seed_quality_profile(
        storage,
        QualityProfile {
            upgrade_allowed: false,
            ..test_util::quality_profile(name, media_type, &[tier], tier)
        },
    )
    .await
}

async fn create_movie(storage: &Storage, tmdb: u32, placement: Placement) {
    storage
        .movies()
        .create(&NewMovie {
            year: Some(1999),
            ..test_util::new_movie(tmdb, &format!("Movie {tmdb}"), placement)
        })
        .await
        .expect("a movie inserts");
}

#[tokio::test]
async fn create_round_trips_by_id() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.quality_profiles();
    let created = repo.create(&sample("Custom")).await.expect("create");
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(created, loaded);
    assert_eq!(profile("Custom"), loaded.profile);
}

#[tokio::test]
async fn fresh_db_is_seeded_with_movie_tv_and_music_defaults() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let listed = storage.quality_profiles().list().await.expect("list");
    assert_eq!(
        3,
        listed.len(),
        "fresh DB carries the seeded movie, TV, and music profiles"
    );
    let expected_allowed = BTreeSet::from([
        QualityTier::WebDl1080p,
        QualityTier::BluRay1080p,
        QualityTier::WebDl720p,
        QualityTier::BluRay720p,
    ]);
    let expected_order = vec![
        QualityTier::WebDl1080p,
        QualityTier::BluRay1080p,
        QualityTier::WebDl720p,
        QualityTier::BluRay720p,
    ];
    for media_type in [MediaType::Movies, MediaType::Tv] {
        let seed = &listed
            .iter()
            .find(|record| record.profile.media_type == media_type)
            .unwrap_or_else(|| panic!("a {media_type:?} profile must be seeded"))
            .profile;
        assert_eq!("HD English", seed.name);
        assert_eq!(expected_allowed, seed.allowed);
        assert_eq!(expected_order, seed.preferred_order);
        assert!(seed.upgrade_allowed);
        assert_eq!(QualityTier::WebDl1080p, seed.cutoff);
        assert_eq!(ProfileLanguage::Only(Language::English), seed.language);
    }
    let music = &listed
        .iter()
        .find(|record| record.profile.media_type == MediaType::Music)
        .expect("a music profile must be seeded")
        .profile;
    assert_eq!(
        &QualityProfile {
            name: "High Quality".to_owned(),
            media_type: MediaType::Music,
            allowed: BTreeSet::from([
                QualityTier::Flac,
                QualityTier::Mp3_320,
                QualityTier::Mp3_V0,
                QualityTier::Vorbis_High,
            ]),
            preferred_order: vec![
                QualityTier::Flac,
                QualityTier::Mp3_320,
                QualityTier::Vorbis_High,
                QualityTier::Mp3_V0,
            ],
            upgrade_allowed: false,
            cutoff: QualityTier::Flac,
            language: ProfileLanguage::Any,
        },
        music,
        "the seeded music profile takes MP3 V0 last and never upgrades",
    );
}

#[tokio::test]
async fn the_seeded_music_profile_accepts_mp3_v0_as_its_last_resort() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let music = storage
        .quality_profiles()
        .list()
        .await
        .expect("list")
        .into_iter()
        .find(|record| record.profile.media_type == MediaType::Music)
        .expect("a music profile must be seeded")
        .profile;
    // Only the last-resort facts: the seeded-profile test above compares the
    // whole profile (name, the other tiers, cutoff, upgrades, language).
    assert_eq!(
        (true, Some(&QualityTier::Mp3_V0)),
        (
            music.allows(QualityTier::Mp3_V0),
            music.preferred_order.last()
        ),
        "MP3 V0 is allowed and ranked below every other tier: {music:?}",
    );
}

#[tokio::test]
async fn update_replaces_the_policy() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.quality_profiles();
    let created = repo.create(&sample("Before")).await.expect("create");
    let mut next = profile("After");
    next.upgrade_allowed = false;
    next.cutoff = QualityTier::WebDl720p;
    let updated = repo
        .update(
            created.id,
            &QualityProfileUpdate {
                profile: next.clone(),
            },
        )
        .await
        .expect("update")
        .expect("some");
    assert_eq!(next, updated.profile);
    // created_at is immutable.
    assert_eq!(created.created_at, updated.created_at);
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(next, loaded.profile);
}

#[tokio::test]
async fn create_and_update_round_trip_the_language() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.quality_profiles();
    let mut italian = profile("Italian");
    italian.language = ProfileLanguage::Only(Language::Italian);
    let created = repo
        .create(&NewQualityProfile {
            profile: italian,
            created_at: at(100),
        })
        .await
        .expect("create");
    let mut any = created.profile.clone();
    any.language = ProfileLanguage::Any;
    repo.update(created.id, &QualityProfileUpdate { profile: any })
        .await
        .expect("update")
        .expect("some");

    assert_eq!(
        (
            ProfileLanguage::Only(Language::Italian),
            ProfileLanguage::Any
        ),
        (
            created.profile.language,
            repo.by_id(created.id)
                .await
                .expect("by_id")
                .expect("some")
                .profile
                .language,
        ),
        "create stores the language it is given and update replaces it",
    );
}

#[tokio::test]
async fn an_unknown_stored_language_is_malformed_data() {
    let TestStorage { storage, dir: _dir } = storage().await;
    sqlx::query("UPDATE quality_profiles SET language = 'english' WHERE id = 1")
        .execute(storage.pool().write())
        .await
        .expect("store an unknown language");

    let read = storage.quality_profiles().by_id(1).await;

    assert!(
        matches!(read, Err(StorageError::MalformedData(ref message)) if message.contains("english")),
        "a stored language the vocabulary does not hold is malformed data, got {read:?}",
    );
}

#[tokio::test]
async fn update_missing_row_returns_none() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let result = storage
        .quality_profiles()
        .update(
            9_999,
            &QualityProfileUpdate {
                profile: profile("nope"),
            },
        )
        .await
        .expect("update");
    assert_eq!(None, result);
}

#[tokio::test]
async fn delete_removes_the_row() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.quality_profiles();
    let created = repo.create(&sample("d")).await.expect("create");
    repo.delete(created.id).await.expect("delete");
    assert_eq!(None, repo.by_id(created.id).await.expect("by_id"));
}

#[tokio::test]
async fn default_for_is_the_oldest_profile_of_the_media() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.quality_profiles();
    let seeded = repo
        .list()
        .await
        .expect("the quality profiles read from storage")
        .into_iter()
        .find(|record| record.profile.media_type == MediaType::Music)
        .expect("a seeded music profile")
        .id;
    let later = repo
        .create(&NewQualityProfile {
            profile: QualityProfile {
                media_type: MediaType::Music,
                allowed: BTreeSet::from([QualityTier::Flac]),
                preferred_order: vec![QualityTier::Flac],
                cutoff: QualityTier::Flac,
                ..profile("Later music")
            },
            created_at: Timestamp::now(),
        })
        .await
        .expect("a later music profile inserts")
        .id;

    assert_eq!(
        Some(seeded),
        repo.default_for(MediaType::Music)
            .await
            .expect("the default lookup reads storage"),
        "the seeded music profile, not the later one ({later})",
    );
}

#[tokio::test]
async fn default_for_is_none_once_the_media_has_no_profile() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.quality_profiles();
    let only = repo
        .default_for(MediaType::Music)
        .await
        .expect("the default lookup reads storage")
        .expect("a seeded music profile");
    repo.delete(only)
        .await
        .expect("the unreferenced music profile deletes");

    assert_eq!(
        None,
        repo.default_for(MediaType::Music)
            .await
            .expect("the default lookup reads storage")
    );
}

#[tokio::test]
async fn count_references_counts_a_referencing_movie() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let created = storage
        .quality_profiles()
        .create(&sample("Referenced"))
        .await
        .expect("create");

    // A fresh profile has no references.
    let before = storage
        .quality_profiles()
        .count_references(created.id)
        .await
        .expect("count");
    assert_eq!(super::ProfileReferenceCounts::default(), before);
    assert!(!before.any());

    let placement = Placement {
        root_folder_id: test_util::seed_root_folder(&storage, "/data/movies", MediaType::Movies)
            .await,
        quality_profile_id: created.id,
    };
    storage
        .movies()
        .create(&NewMovie {
            year: Some(1999),
            added_at: at(2_000),
            ..test_util::new_movie(550, "Fight Club", placement)
        })
        .await
        .expect("movie");

    let after = storage
        .quality_profiles()
        .count_references(created.id)
        .await
        .expect("count");
    assert_eq!(
        super::ProfileReferenceCounts {
            movies: 1,
            series: 0,
            artists: 0,
        },
        after
    );
    assert!(after.any());
}

#[tokio::test]
async fn title_counts_count_every_movie_series_and_artist_by_profile() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let movies = create_profile(&storage, "Movies", MediaType::Movies).await;
    let tv = create_profile(&storage, "Tv", MediaType::Tv).await;
    let music = create_profile(&storage, "Music", MediaType::Music).await;
    let unused = create_profile(&storage, "Unused", MediaType::Movies).await;
    let movie_root = test_util::seed_root_folder(&storage, "/data/movies", MediaType::Movies).await;
    let tv_root = test_util::seed_root_folder(&storage, "/data/tv", MediaType::Tv).await;
    let music_root = test_util::seed_root_folder(&storage, "/data/music", MediaType::Music).await;
    let movie_placement = Placement {
        root_folder_id: movie_root,
        quality_profile_id: movies,
    };
    create_movie(&storage, 550, movie_placement).await;
    create_movie(&storage, 551, movie_placement).await;
    let tv_placement = Placement {
        root_folder_id: tv_root,
        quality_profile_id: tv,
    };
    storage
        .series()
        .create(&NewSeries {
            year: Some(2008),
            ..test_util::new_series(1, "Series", tv_placement)
        })
        .await
        .expect("a series inserts");
    let metadata_profile_id = storage
        .metadata_profiles()
        .list()
        .await
        .expect("the metadata profiles list")
        .first()
        .expect("the migrations seed a metadata profile")
        .id;
    let music_placement = Placement {
        root_folder_id: music_root,
        quality_profile_id: music,
    };
    storage
        .artists()
        .create(&test_util::new_artist(
            "Artist",
            music_placement,
            metadata_profile_id,
        ))
        .await
        .expect("an artist inserts");

    let counts = storage
        .quality_profiles()
        .title_counts()
        .await
        .expect("the title counts read");

    assert_eq!(HashMap::from([(movies, 2), (tv, 1), (music, 1)]), counts);
    assert_eq!(None, counts.get(&unused));
}
