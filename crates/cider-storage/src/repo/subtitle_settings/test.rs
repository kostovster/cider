use std::collections::BTreeSet;

use cider_common::crypto::{CryptoError, Encryptor};
use cider_core::{MediaType, QualityTier, SubtitleLanguage};
use sqlx::Row as _;
use sqlx::sqlite::SqliteRow;

use crate::Storage;
use crate::error::StorageError;
use crate::test_util::{self, Placement, TestStorage, at, storage};

use super::{MissingPart, SubtitleChoices, SubtitleSettings, WorkOrder};

const MODELS_URL: &str = "http://192.168.1.10:8086/v1";
const API_KEY: &str = "models-secret";

#[tokio::test]
async fn a_fresh_database_reads_the_switched_off_seeded_row() {
    let TestStorage { storage, dir: _dir } = storage().await;

    let settings = storage
        .subtitle_settings()
        .get()
        .await
        .expect("the seeded row reads");

    assert_eq!(
        SubtitleSettings {
            choices: nothing_entered(),
            updated_at: None,
        },
        settings,
        "nothing is entered and nothing is made",
    );
    storage.close().await;
}

#[tokio::test]
async fn put_round_trips_every_choice() {
    let TestStorage { storage, dir: _dir } = storage().await;

    let stored = put(&storage, &all_entered(), 1_700_000_000).await;
    let reread = storage
        .subtitle_settings()
        .get()
        .await
        .expect("the stored row reads back");

    assert_eq!(
        (
            SubtitleSettings {
                choices: all_entered(),
                updated_at: Some(1_700_000_000),
            },
            stored.clone(),
        ),
        (stored, reread),
        "put returns what was entered, the API key in plaintext, and a re-read matches it",
    );
    storage.close().await;
}

#[tokio::test]
async fn the_languages_come_back_as_a_set() {
    let TestStorage { storage, dir: _dir } = storage().await;
    sqlx::query(r#"UPDATE subtitle_settings SET languages = '["bg","es","bg"]' WHERE id = 1"#)
        .execute(storage.pool().write())
        .await
        .expect("the raw languages are written");

    let read = storage
        .subtitle_settings()
        .get()
        .await
        .expect("the languages read");
    sqlx::query(r#"UPDATE subtitle_settings SET languages = '["es","fr"]' WHERE id = 1"#)
        .execute(storage.pool().write())
        .await
        .expect("the raw languages are written");
    let unknown = storage.subtitle_settings().get().await;

    assert_eq!(
        BTreeSet::from([SubtitleLanguage::Spanish, SubtitleLanguage::Bulgarian]),
        read.choices.languages,
    );
    assert!(
        matches!(&unknown, Err(StorageError::MalformedData(text)) if text.contains("\"fr\"")),
        "a stored language cider makes no subtitles in is named, got {unknown:?}",
    );
    storage.close().await;
}

#[tokio::test]
async fn the_api_key_is_stored_encrypted() {
    let TestStorage { storage, dir } = storage().await;
    put(&storage, &all_entered(), 1).await;

    let blob = stored_api_key_blob(&storage)
        .await
        .expect("the stored row holds an api_key_enc blob");
    let decrypted = Encryptor::load(dir.path())
        .expect("the instance key loads")
        .decrypt(&blob)
        .expect("the blob decrypts under the instance key")
        .to_vec();

    assert_eq!(
        (false, API_KEY.as_bytes().to_vec()),
        (
            blob.windows(API_KEY.len())
                .any(|window| window == API_KEY.as_bytes()),
            decrypted,
        ),
        "the stored api_key_enc carries no plaintext and decrypts to the key under the \
         instance Encryptor",
    );
    storage.close().await;
}

#[tokio::test]
async fn a_none_api_key_stores_null() {
    let TestStorage { storage, dir: _dir } = storage().await;
    put(&storage, &all_entered(), 1).await;

    let cleared = put(&storage, &nothing_entered(), 2).await;

    assert_eq!(
        (
            SubtitleSettings {
                choices: nothing_entered(),
                updated_at: Some(2),
            },
            None,
        ),
        (cleared, stored_api_key_blob(&storage).await),
        "a whole-row write with nothing entered clears the row and stores no key",
    );
    storage.close().await;
}

#[tokio::test]
async fn debug_redacts_the_api_key() {
    let choices = all_entered();
    let order = choices.work_order().expect("every part is entered");
    let TestStorage { storage, dir: _dir } = storage().await;
    let stored = put(&storage, &choices, 1).await;

    let rendered = [
        format!("{choices:?}"),
        format!("{order:?}"),
        format!("{stored:?}"),
    ];

    assert_eq!(
        [(false, true, true); 3],
        rendered.map(|text| (
            text.contains(API_KEY),
            text.contains("<redacted>"),
            text.contains(MODELS_URL),
        )),
        "the choices, the work order and the record show the URL and redact the API key",
    );
    storage.close().await;
}

#[tokio::test]
async fn put_stamps_updated_at_from_the_write_clock() {
    let TestStorage { storage, dir: _dir } = storage().await;

    let first = put(&storage, &all_entered(), 1_700_000_000).await;
    let second = put(&storage, &all_entered(), 1_700_000_060).await;

    // Only `updated_at` is under test; the choices are the same in both puts and
    // covered by `put_round_trips_every_choice`.
    assert_eq!(
        (Some(1_700_000_000), Some(1_700_000_060)),
        (first.updated_at, second.updated_at),
        "each put stamps updated_at with the caller's write clock",
    );
    storage.close().await;
}

#[tokio::test]
async fn get_reports_a_crypto_error_for_a_key_that_does_not_decrypt_or_is_not_utf8() {
    let TestStorage { storage, dir } = storage().await;
    let not_utf8 = Encryptor::load(dir.path())
        .expect("the instance key loads")
        .encrypt(&[0xff, 0xfe])
        .expect("the non-UTF-8 bytes encrypt");
    for blob in [vec![0; 64], not_utf8] {
        sqlx::query("UPDATE subtitle_settings SET api_key_enc = ?1 WHERE id = 1")
            .bind(blob)
            .execute(storage.pool().write())
            .await
            .expect("the raw blob is written");

        let read = storage.subtitle_settings().get().await;

        assert!(
            matches!(
                read,
                Err(StorageError::Crypto {
                    source: CryptoError::Decryption
                })
            ),
            "a stored api_key_enc that holds no key reads as a decryption error, got {read:?}",
        );
    }
    storage.close().await;
}

#[test]
fn a_work_order_names_the_first_part_that_lacks() {
    let off = SubtitleChoices {
        make_subtitles: false,
        ..all_entered()
    };

    assert_eq!(
        [
            Err(MissingPart::Address),
            Err(MissingPart::Address),
            Err(MissingPart::TranslatingModel),
            Err(MissingPart::Language),
            Ok(WorkOrder {
                url: MODELS_URL.to_owned(),
                api_key: Some(API_KEY.to_owned()),
                translating_model: "translator".to_owned(),
                listening_model: Some("listener".to_owned()),
                languages: BTreeSet::from([SubtitleLanguage::Spanish, SubtitleLanguage::Bulgarian]),
            }),
        ],
        [
            nothing_entered(),
            SubtitleChoices {
                url: None,
                ..off.clone()
            },
            SubtitleChoices {
                translating_model: None,
                languages: BTreeSet::new(),
                ..off.clone()
            },
            SubtitleChoices {
                languages: BTreeSet::new(),
                ..off.clone()
            },
            off,
        ]
        .map(|choices| choices.work_order()),
        "the address comes first, then the model, then the languages, with the switch off too",
    );
}

#[tokio::test]
async fn a_switch_that_is_on_with_a_part_lacking_is_not_stored() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let before = put(&storage, &all_entered(), 1).await;

    let refused = storage
        .subtitle_settings()
        .put(
            &SubtitleChoices {
                languages: BTreeSet::new(),
                ..all_entered()
            },
            2,
        )
        .await;

    assert!(
        matches!(refused, Err(StorageError::Query { .. })),
        "the table refuses it, got {refused:?}",
    );
    assert_eq!(
        before,
        storage
            .subtitle_settings()
            .get()
            .await
            .expect("the row reads"),
        "what was stored stands",
    );
    storage.close().await;
}

#[tokio::test]
async fn another_address_or_model_ends_every_wait_and_another_language_none() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let same = all_entered();
    put(&storage, &same, 1).await;
    seed_a_waiting_video(&storage).await;
    let waiting = (3, 500);

    for (choices, expected) in [
        (
            SubtitleChoices {
                languages: BTreeSet::from([SubtitleLanguage::German]),
                api_key: None,
                ..same.clone()
            },
            waiting,
        ),
        (
            SubtitleChoices {
                url: Some("http://192.168.1.10:8087/v1".to_owned()),
                ..same.clone()
            },
            (0, 0),
        ),
        (
            SubtitleChoices {
                translating_model: Some("another".to_owned()),
                ..same.clone()
            },
            (0, 0),
        ),
        (
            SubtitleChoices {
                listening_model: None,
                ..same.clone()
            },
            (0, 0),
        ),
    ] {
        put(&storage, &same, 1).await;
        sqlx::query("UPDATE subtitle_work SET failures = 3, next_at = 500")
            .execute(storage.pool().write())
            .await
            .expect("the video waits");

        put(&storage, &choices, 2).await;

        let wait: (i64, i64) = sqlx::query_as("SELECT failures, next_at FROM subtitle_work")
            .fetch_one(storage.pool().read())
            .await
            .expect("the wait reads");
        assert_eq!(expected, wait, "after {choices:?}");
    }
    storage.close().await;
}

fn nothing_entered() -> SubtitleChoices {
    SubtitleChoices {
        make_subtitles: false,
        languages: BTreeSet::new(),
        url: None,
        api_key: None,
        translating_model: None,
        listening_model: None,
    }
}

fn all_entered() -> SubtitleChoices {
    SubtitleChoices {
        make_subtitles: true,
        languages: BTreeSet::from([SubtitleLanguage::Spanish, SubtitleLanguage::Bulgarian]),
        url: Some(MODELS_URL.to_owned()),
        api_key: Some(API_KEY.to_owned()),
        translating_model: Some("translator".to_owned()),
        listening_model: Some("listener".to_owned()),
    }
}

async fn put(storage: &Storage, choices: &SubtitleChoices, updated_at: i64) -> SubtitleSettings {
    storage
        .subtitle_settings()
        .put(choices, updated_at)
        .await
        .expect("the put is stored")
}

async fn stored_api_key_blob(storage: &Storage) -> Option<Vec<u8>> {
    sqlx::query("SELECT api_key_enc FROM subtitle_settings WHERE id = 1")
        .map(|row: SqliteRow| row.get::<Option<Vec<u8>>, _>("api_key_enc"))
        .fetch_one(storage.pool().read())
        .await
        .expect("the singleton row reads raw")
}

async fn seed_a_waiting_video(storage: &Storage) {
    let placement = Placement::on_seeded_profile(storage, MediaType::Movies, "/data/movies").await;
    let movie = storage
        .movies()
        .create(&test_util::new_movie(1, "Harbor Lights", placement))
        .await
        .expect("the movie is seeded");
    storage
        .movie_files()
        .insert(&test_util::movie_file(
            movie.id,
            "/data/movies/Harbor Lights.mkv".to_owned(),
            1,
            QualityTier::WebDl1080p,
            at(1),
        ))
        .await
        .expect("its file is seeded");
    sqlx::query("INSERT INTO subtitle_work (movie_file_id) SELECT id FROM movie_files")
        .execute(storage.pool().write())
        .await
        .expect("its work is seeded");
}
