#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use std::num::NonZeroU32;

use cider_core::{
    ApiKeyCredential, CaptchaCookieCredential, FormLoginCredential, IndexerAuth, IndexerTimeout,
    SessionCookieCredential, TrackerKind,
};
use sqlx::Row as _;

use crate::repo::{Judge, SitOut, SitOutDetail, SourceCause};
use crate::test_util::{self, TestStorage, storage};

use super::{FormLoginUpdate, IndexerRecord, IndexerUpdate, NewIndexer};

fn sample(name: &str, auth: IndexerAuth) -> NewIndexer {
    NewIndexer {
        name: name.to_owned(),
        kind: TrackerKind::Newznab,
        url: "https://indexer.example".to_owned(),
        auth,
        categories: test_util::categories(&[2040, 5040]),
        enabled: true,
        priority: 10,
        timeout_secs: None,
        created_at: 1,
    }
}

fn timeout(secs: u32) -> IndexerTimeout {
    IndexerTimeout::new(secs).expect("a timeout in range")
}

fn api_key_auth() -> IndexerAuth {
    IndexerAuth::ApiKey(ApiKeyCredential::new("super-secret-key".to_owned()))
}

#[tokio::test]
async fn api_key_auth_round_trips_by_id() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.indexers();
    let created = repo
        .create(&sample("api", api_key_auth()))
        .await
        .expect("create");
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(created, loaded);
    assert_eq!(api_key_auth(), loaded.auth);
    assert_eq!(test_util::categories(&[2040, 5040]), loaded.categories);
}

#[tokio::test]
async fn session_cookie_auth_round_trips() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.indexers();
    let auth = IndexerAuth::SessionCookie(SessionCookieCredential::new("session=abc".to_owned()));
    let created = repo
        .create(&sample("cookie", auth.clone()))
        .await
        .expect("create");
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(auth, loaded.auth);
}

#[tokio::test]
async fn form_login_auth_round_trips() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.indexers();
    let auth = IndexerAuth::FormLogin(FormLoginCredential::new(
        "alice".to_owned(),
        "hunter2".to_owned(),
    ));
    let created = repo
        .create(&sample("form", auth.clone()))
        .await
        .expect("create");
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(auth, loaded.auth);
}

#[tokio::test]
async fn captcha_gated_cookie_auth_round_trips() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.indexers();
    let auth = IndexerAuth::CaptchaGatedCookie(CaptchaCookieCredential::new("cap=xyz".to_owned()));
    let created = repo
        .create(&sample("captcha", auth.clone()))
        .await
        .expect("create");
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(auth, loaded.auth);
}

#[tokio::test]
async fn none_auth_round_trips_with_null_secret() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.indexers();
    let created = repo
        .create(&sample("none", IndexerAuth::None))
        .await
        .expect("create");
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(IndexerAuth::None, loaded.auth);

    // The blob column must be NULL for a no-auth row.
    let blob: Option<Vec<u8>> = sqlx::query("SELECT auth_secret_enc FROM indexers WHERE id = ?1")
        .bind(created.id)
        .map(|row: sqlx::sqlite::SqliteRow| row.get::<Option<Vec<u8>>, _>("auth_secret_enc"))
        .fetch_one(storage.pool().read())
        .await
        .expect("raw select");
    assert_eq!(None, blob, "none-auth must store a NULL secret blob");
}

#[tokio::test]
async fn a_stored_row_of_an_unknown_kind_fails_the_read_naming_it() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let id: i64 = sqlx::query(
        "INSERT INTO indexers
                 (name, kind, url, auth_kind, categories, enabled, priority, created_at)
             VALUES ('leftover', 'rarbg', 'https://rarbg.example', 'none', '[]', 1, 1, 1)
             RETURNING id",
    )
    .map(|row: sqlx::sqlite::SqliteRow| row.get::<i64, _>("id"))
    .fetch_one(storage.pool().write())
    .await
    .expect("seed a row of a kind cider no longer has");
    let repo = storage.indexers();

    let expected = format!("malformed stored data: indexers row {id}: unknown kind \"rarbg\"");
    assert_eq!(
        (Some(expected.clone()), Some(expected)),
        (
            repo.list().await.err().map(|err| err.to_string()),
            repo.by_id(id).await.err().map(|err| err.to_string()),
        ),
        "the read fails, naming the table, the row and the stored value"
    );
}

#[tokio::test]
async fn a_stored_category_that_is_not_a_code_fails_the_read_naming_it() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let id: i64 = sqlx::query(
        "INSERT INTO indexers
                 (name, kind, url, auth_kind, categories, enabled, priority, created_at)
             VALUES ('hand-edited', 'torznab', 'https://t.example', 'none', '[\"2040\",\"x\"]', 1, 1, 1)
             RETURNING id",
    )
    .map(|row: sqlx::sqlite::SqliteRow| row.get::<i64, _>("id"))
    .fetch_one(storage.pool().write())
    .await
    .expect("seed a row storing a category that is no code");
    let repo = storage.indexers();

    let expected = format!("malformed stored data: indexers row {id}: category \"x\"");
    assert_eq!(
        (Some(expected.clone()), Some(expected)),
        (
            repo.list().await.err().map(|err| err.to_string()),
            repo.by_id(id).await.err().map(|err| err.to_string()),
        ),
        "the read fails, naming the table, the row and the stored token"
    );
}

#[tokio::test]
async fn a_stored_timeout_outside_its_range_fails_the_read_naming_it() {
    let mut expected = Vec::new();
    let mut read = Vec::new();
    for secs in [9_999_i64, 0, -5] {
        let TestStorage { storage, dir: _dir } = storage().await;
        let id: i64 = sqlx::query(
            "INSERT INTO indexers
                     (name, kind, url, auth_kind, categories, enabled, priority, timeout_secs,
                      created_at)
                 VALUES ('hand-edited', 'torznab', 'https://t.example', 'none', '[\"2040\"]', 1,
                         1, ?1, 1)
                 RETURNING id",
        )
        .bind(secs)
        .map(|row: sqlx::sqlite::SqliteRow| row.get::<i64, _>("id"))
        .fetch_one(storage.pool().write())
        .await
        .expect("seed a row storing a timeout outside 1..=25");
        let repo = storage.indexers();
        let message = format!("malformed stored data: indexers row {id}: timeout_secs {secs}");
        expected.push((Some(message.clone()), Some(message)));
        read.push((
            repo.list().await.err().map(|err| err.to_string()),
            repo.by_id(id).await.err().map(|err| err.to_string()),
        ));
    }

    assert_eq!(
        expected, read,
        "the read fails, naming the table, the row and the stored value"
    );
}

#[tokio::test]
async fn stored_auth_secret_is_ciphertext_not_plaintext() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.indexers();
    let created = repo
        .create(&sample("enc", api_key_auth()))
        .await
        .expect("create");

    let blob: Vec<u8> = sqlx::query("SELECT auth_secret_enc FROM indexers WHERE id = ?1")
        .bind(created.id)
        .map(|row: sqlx::sqlite::SqliteRow| row.get::<Vec<u8>, _>("auth_secret_enc"))
        .fetch_one(storage.pool().read())
        .await
        .expect("raw select");

    assert!(
        !blob
            .windows(b"super-secret-key".len())
            .any(|w| w == b"super-secret-key"),
        "plaintext must not appear anywhere in the stored blob",
    );
}

#[tokio::test]
async fn debug_redacts_secrets_on_input_and_record() {
    let input = sample("redaction", api_key_auth());
    let rendered = format!("{input:?}");
    assert!(
        !rendered.contains("super-secret-key"),
        "NewIndexer Debug leaked a secret: {rendered}"
    );

    let TestStorage { storage, dir: _dir } = storage().await;
    let created = storage.indexers().create(&input).await.expect("create");
    let rendered = format!("{created:?}");
    assert!(
        !rendered.contains("super-secret-key"),
        "IndexerRecord Debug leaked a secret: {rendered}"
    );
}

#[tokio::test]
async fn list_orders_by_priority_then_id() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.indexers();
    let mut low = sample("low", IndexerAuth::None);
    low.priority = 1;
    let low = repo.create(&low).await.expect("low");
    let mut high = sample("high", IndexerAuth::None);
    high.priority = 99;
    let high = repo.create(&high).await.expect("high");

    let listed = repo.list().await.expect("list");
    assert_eq!(vec![low.id, high.id], vec![listed[0].id, listed[1].id]);
}

#[test]
fn a_record_sits_out_while_its_run_holds() {
    let run = |cause| {
        SitOut::new(
            cause,
            50,
            200,
            NonZeroU32::MIN,
            SitOutDetail::new("x"),
            Judge::Search,
        )
        .expect("a run")
    };
    let record = |sit_out| IndexerRecord {
        sit_out,
        ..unsaved(sample("t", IndexerAuth::None))
    };

    assert_eq!(
        [false, true, false, true],
        [
            record(None).sits_out_default_search(100),
            record(Some(run(SourceCause::RateLimited))).sits_out_default_search(199),
            record(Some(run(SourceCause::RateLimited))).sits_out_default_search(200),
            record(Some(run(SourceCause::Unreachable))).sits_out_default_search(10_000),
        ],
        "a rate limit sits out until its until; a refusal until a probe ends it",
    );
}

#[tokio::test]
async fn an_enabled_indexer_counts_even_with_stored_values_that_do_not_decode() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.indexers();
    let mut disabled = sample("disabled", IndexerAuth::None);
    disabled.enabled = false;

    let none = repo.any_enabled().await.expect("any enabled");
    repo.create(&disabled).await.expect("create");
    let only_disabled = repo.any_enabled().await.expect("any enabled");
    let enabled = repo
        .create(&sample("enabled", IndexerAuth::None))
        .await
        .expect("create");
    sqlx::query(
        "UPDATE indexers
                SET sit_out_cause = 'failed', sit_out_since = 1, sit_out_until = 2,
                    sit_out_strikes = 5000000000, sit_out_detail = 'd', sit_out_judge = 'search'
              WHERE id = ?1",
    )
    .bind(enabled.id)
    .execute(storage.pool().write())
    .await
    .expect("more strikes than a run counts are stored");
    let unreadable = repo.any_enabled().await.expect("any enabled");

    assert_eq!(
        (false, false, true, true),
        (
            none,
            only_disabled,
            unreadable,
            repo.by_id(enabled.id).await.is_err()
        ),
        "none and a disabled one are no enabled indexer; an enabled one is, though its row \
             does not decode",
    );
}

#[tokio::test]
async fn timeout_secs_round_trips_and_updates() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.indexers();
    // Default is NULL (client default).
    let mut input = sample("timeout", IndexerAuth::None);
    input.timeout_secs = Some(timeout(25));
    let created = repo.create(&input).await.expect("create");
    assert_eq!(Some(timeout(25)), created.timeout_secs);
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(Some(timeout(25)), loaded.timeout_secs);

    // A None update keeps the stored value.
    let kept = repo
        .update(
            created.id,
            &IndexerUpdate {
                priority: Some(3),
                ..IndexerUpdate::default()
            },
            1_000,
        )
        .await
        .expect("update")
        .expect("some");
    assert_eq!(Some(timeout(25)), kept.timeout_secs);

    // A supplied value sets it.
    let set = repo
        .update(
            created.id,
            &IndexerUpdate {
                timeout_secs: Some(timeout(12)),
                ..IndexerUpdate::default()
            },
            1_000,
        )
        .await
        .expect("update")
        .expect("some");
    assert_eq!(Some(timeout(12)), set.timeout_secs);
}

#[tokio::test]
async fn delete_removes_the_row() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.indexers();
    let created = repo
        .create(&sample("d", IndexerAuth::None))
        .await
        .expect("create");
    repo.delete(created.id).await.expect("delete");
    assert_eq!(None, repo.by_id(created.id).await.expect("by_id"));
}

#[tokio::test]
async fn update_with_none_auth_keeps_the_stored_auth() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.indexers();
    let created = repo
        .create(&sample("keep", api_key_auth()))
        .await
        .expect("create");
    let updated = repo
        .update(
            created.id,
            &IndexerUpdate {
                name: Some("renamed".to_owned()),
                priority: Some(42),
                ..IndexerUpdate::default()
            },
            1_000,
        )
        .await
        .expect("update")
        .expect("some");
    assert_eq!("renamed", updated.name);
    assert_eq!(42, updated.priority);
    // None auth: credential untouched.
    assert_eq!(api_key_auth(), updated.auth);
}

#[tokio::test]
async fn update_with_some_auth_replaces_it() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.indexers();
    let created = repo
        .create(&sample("rotate", api_key_auth()))
        .await
        .expect("create");
    let rotated = IndexerAuth::ApiKey(ApiKeyCredential::new("rotated-key".to_owned()));
    let updated = repo
        .update(
            created.id,
            &IndexerUpdate {
                auth: Some(rotated.clone()),
                ..IndexerUpdate::default()
            },
            1_000,
        )
        .await
        .expect("update")
        .expect("some");
    assert_eq!(rotated, updated.auth);
    // Round-trips through the DB with the rotated value.
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(rotated, loaded.auth);
}

fn form_login_auth(user: &str, pass: &str) -> IndexerAuth {
    IndexerAuth::FormLogin(FormLoginCredential::new(user.to_owned(), pass.to_owned()))
}

#[tokio::test]
async fn form_login_merge_password_only_keeps_username() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.indexers();
    let created = repo
        .create(&sample("fl", form_login_auth("alice", "old-pw")))
        .await
        .expect("create");
    let updated = repo
        .update(
            created.id,
            &IndexerUpdate {
                form_login_merge: Some(FormLoginUpdate {
                    username: None,
                    password: Some("new-pw".to_owned()),
                }),
                ..IndexerUpdate::default()
            },
            1_000,
        )
        .await
        .expect("update")
        .expect("some");
    // Password rotated, username preserved (never blanked).
    assert_eq!(form_login_auth("alice", "new-pw"), updated.auth);
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(form_login_auth("alice", "new-pw"), loaded.auth);
}

#[tokio::test]
async fn form_login_merge_username_only_keeps_password() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.indexers();
    let created = repo
        .create(&sample("fl2", form_login_auth("alice", "secret-pw")))
        .await
        .expect("create");
    let updated = repo
        .update(
            created.id,
            &IndexerUpdate {
                form_login_merge: Some(FormLoginUpdate {
                    username: Some("bob".to_owned()),
                    password: None,
                }),
                ..IndexerUpdate::default()
            },
            1_000,
        )
        .await
        .expect("update")
        .expect("some");
    // Username changed, password preserved (never blanked).
    assert_eq!(form_login_auth("bob", "secret-pw"), updated.auth);
}

#[tokio::test]
async fn changing_auth_to_form_login_replaces_with_both_fields() {
    // Kind change from api_key TO form_login: there is nothing to merge
    // from, so both fields are supplied and the credential is replaced.
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.indexers();
    let created = repo
        .create(&sample("switch", api_key_auth()))
        .await
        .expect("create");
    let updated = repo
        .update(
            created.id,
            &IndexerUpdate {
                form_login_merge: Some(FormLoginUpdate {
                    username: Some("carol".to_owned()),
                    password: Some("pw".to_owned()),
                }),
                ..IndexerUpdate::default()
            },
            1_000,
        )
        .await
        .expect("update")
        .expect("some");
    assert_eq!(form_login_auth("carol", "pw"), updated.auth);
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(form_login_auth("carol", "pw"), loaded.auth);
}

#[tokio::test]
async fn changing_auth_to_form_login_requires_both_fields() {
    // A kind change with a missing field has nothing to merge from, so it is
    // a contract violation (the client always sends both on a kind change).
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.indexers();
    let created = repo
        .create(&sample("wrong", api_key_auth()))
        .await
        .expect("create");
    let result = repo
        .update(
            created.id,
            &IndexerUpdate {
                form_login_merge: Some(FormLoginUpdate {
                    password: Some("x".to_owned()),
                    ..FormLoginUpdate::default()
                }),
                ..IndexerUpdate::default()
            },
            1_000,
        )
        .await;
    assert!(
        matches!(result, Err(crate::error::StorageError::MalformedData(_))),
        "changing to form_login without both fields is a contract violation"
    );
}

#[tokio::test]
async fn update_can_replace_auth_with_none() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.indexers();
    let created = repo
        .create(&sample("drop-auth", api_key_auth()))
        .await
        .expect("create");
    let updated = repo
        .update(
            created.id,
            &IndexerUpdate {
                auth: Some(IndexerAuth::None),
                ..IndexerUpdate::default()
            },
            1_000,
        )
        .await
        .expect("update")
        .expect("some");
    assert_eq!(IndexerAuth::None, updated.auth);
}

#[tokio::test]
async fn update_missing_row_returns_none() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.indexers();
    let result = repo
        .update(9_999, &IndexerUpdate::default(), 1_000)
        .await
        .expect("update");
    assert_eq!(None, result);
}

#[tokio::test]
async fn update_debug_redacts_rotated_secret() {
    let update = IndexerUpdate {
        auth: Some(api_key_auth()),
        ..IndexerUpdate::default()
    };
    let rendered = format!("{update:?}");
    assert!(
        !rendered.contains("super-secret-key"),
        "IndexerUpdate Debug leaked a secret: {rendered}"
    );
}

#[test]
fn form_login_update_debug_redacts_the_password() {
    let update = FormLoginUpdate {
        username: Some("alice".to_owned()),
        password: Some("new-pw".to_owned()),
    };
    assert_eq!(
        r#"FormLoginUpdate { username: Some("alice"), password: Some("<redacted>") }"#,
        format!("{update:?}"),
    );
}

#[tokio::test]
async fn with_update_is_the_row_update_would_store() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.indexers();
    let created = repo
        .create(&sample("fl", form_login_auth("alice", "old-pw")))
        .await
        .expect("create");
    let update = IndexerUpdate {
        name: Some("renamed".to_owned()),
        url: Some("https://moved.example".to_owned()),
        form_login_merge: Some(FormLoginUpdate {
            username: None,
            password: Some("new-pw".to_owned()),
        }),
        categories: Some(test_util::categories(&[2040])),
        enabled: Some(false),
        priority: Some(3),
        timeout_secs: Some(timeout(20)),
        ..IndexerUpdate::default()
    };

    let unsaved = created.clone().with_update(&update).expect("with_update");
    let stored = repo
        .update(created.id, &update, 1_000)
        .await
        .expect("update")
        .expect("some");

    assert_eq!(stored, unsaved);
}

#[tokio::test]
async fn with_update_is_the_row_update_would_store_for_credential_changes() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.indexers();
    let cases = [
        (
            "replaced credential on a moved host",
            IndexerUpdate {
                url: Some("https://moved.example".to_owned()),
                auth: Some(form_login_auth("bob", "fresh-pw")),
                ..IndexerUpdate::default()
            },
        ),
        (
            "kind change to form_login",
            IndexerUpdate {
                form_login_merge: Some(FormLoginUpdate {
                    username: Some("carol".to_owned()),
                    password: Some("carol-pw".to_owned()),
                }),
                ..IndexerUpdate::default()
            },
        ),
        (
            "credential removed",
            IndexerUpdate {
                auth: Some(IndexerAuth::None),
                ..IndexerUpdate::default()
            },
        ),
    ];
    for (case, update) in cases {
        let created = repo
            .create(&sample(case, api_key_auth()))
            .await
            .expect("create");

        let unsaved = created.clone().with_update(&update).expect("with_update");
        let stored = repo
            .update(created.id, &update, 1_000)
            .await
            .expect("update")
            .expect("some");

        assert_eq!(stored, unsaved, "{case}");
    }
}

#[test]
fn with_update_keeps_every_omitted_field() {
    let record = sample("kept", api_key_auth());
    let unchanged = unsaved(record.clone())
        .with_update(&IndexerUpdate::default())
        .expect("with_update");

    assert_eq!(unsaved(record), unchanged);
}

#[test]
fn with_update_refuses_a_form_login_kind_change_missing_a_field() {
    let result = unsaved(sample("wrong", api_key_auth())).with_update(&IndexerUpdate {
        form_login_merge: Some(FormLoginUpdate {
            password: Some("x".to_owned()),
            ..FormLoginUpdate::default()
        }),
        ..IndexerUpdate::default()
    });

    assert!(
        matches!(result, Err(crate::error::StorageError::MalformedData(_))),
        "the same contract violation update() refuses: {result:?}"
    );
}

fn unsaved(new: NewIndexer) -> IndexerRecord {
    IndexerRecord {
        id: 0,
        name: new.name,
        kind: new.kind,
        url: new.url,
        auth: new.auth,
        categories: new.categories,
        enabled: new.enabled,
        priority: new.priority,
        timeout_secs: new.timeout_secs,
        created_at: new.created_at,
        last_health_check_at: None,
        sit_out: None,
    }
}
