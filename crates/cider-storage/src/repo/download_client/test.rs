#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use super::{
    ClientVerdict, DownloadClientRecord, DownloadClientUpdate, NewDownloadClient, PathMappingPair,
    UnreadRun,
};
use crate::error::StorageError;
use crate::repo::{GrabbedBy, NewGrab};
use crate::storage::Storage;
use crate::test_util::{TestStorage, storage};
use cider_core::{DownloadClientAuthKind, DownloadClientKind, GrabStatus, Health};
use sqlx::Row as _;

fn sample(name: &str) -> NewDownloadClient {
    NewDownloadClient {
        name: name.to_owned(),
        kind: DownloadClientKind::Qbittorrent,
        url: "http://127.0.0.1:8080".to_owned(),
        auth_kind: DownloadClientAuthKind::Password,
        username: Some("admin".to_owned()),
        password: Some("hunter2".to_owned()),
        path_mappings: Vec::new(),
        downloads_dir: None,
        enabled: true,
        created_at: 1,
    }
}

#[tokio::test]
async fn debug_redacts_password_on_input_and_record() {
    let input = sample("redaction");
    let rendered = format!("{input:?}");
    assert!(
        !rendered.contains("hunter2"),
        "NewDownloadClient Debug leaked the password: {rendered}"
    );
    assert!(rendered.contains("<redacted>"));

    let TestStorage { storage, dir: _dir } = storage().await;
    let created = storage
        .download_clients()
        .create(&input)
        .await
        .expect("create");
    let rendered = format!("{created:?}");
    assert!(
        !rendered.contains("hunter2"),
        "DownloadClientRecord Debug leaked the password: {rendered}"
    );
    assert!(rendered.contains("<redacted>"));
}

#[tokio::test]
async fn a_stored_row_of_an_unknown_kind_or_auth_kind_fails_the_read_naming_it() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.download_clients();
    let mut expected = Vec::new();
    let mut read = Vec::new();
    for (kind, auth_kind, wrong) in [
        ("transmission", "subnet", "kind \"transmission\""),
        ("qbittorrent", "kerberos", "auth_kind \"kerberos\""),
    ] {
        let id: i64 = sqlx::query(
            "INSERT INTO download_clients (name, kind, url, auth_kind, enabled, created_at)
                 VALUES ('leftover', ?1, 'http://127.0.0.1:8080', ?2, 1, 1)
                 RETURNING id",
        )
        .bind(kind)
        .bind(auth_kind)
        .map(|row: sqlx::sqlite::SqliteRow| row.get::<i64, _>("id"))
        .fetch_one(storage.pool().write())
        .await
        .expect("seed a row cider cannot read");
        let error = Some(format!(
            "malformed stored data: download_clients row {id}: unknown {wrong}"
        ));
        expected.push((error.clone(), error));
        read.push((
            repo.by_id(id).await.err().map(|err| err.to_string()),
            repo.list().await.err().map(|err| err.to_string()),
        ));
        sqlx::query("DELETE FROM download_clients WHERE id = ?1")
            .bind(id)
            .execute(storage.pool().write())
            .await
            .expect("clear the seeded row");
    }

    assert_eq!(
        expected, read,
        "each read fails, naming the table, the row and the stored value"
    );
}

#[tokio::test]
async fn a_stored_health_naming_no_verdict_fails_the_read_naming_it() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.download_clients();
    let created = repo.create(&sample("bogus")).await.expect("create");
    sqlx::query("UPDATE download_clients SET health = 'bogus' WHERE id = ?1")
        .bind(created.id)
        .execute(storage.pool().write())
        .await
        .expect("store a health cider never writes");
    let error = Some(format!(
        "malformed stored data: download_clients row {}: unknown health \"bogus\"",
        created.id
    ));

    assert_eq!(
        (error.clone(), error),
        (
            repo.by_id(created.id)
                .await
                .err()
                .map(|err| err.to_string()),
            repo.list().await.err().map(|err| err.to_string()),
        ),
        "each read fails, naming the row and the stored health"
    );
}

#[tokio::test]
async fn create_then_round_trips_by_id_with_plaintext_password() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.download_clients();
    let created = repo.create(&sample("qbit")).await.expect("create");
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(created, loaded);
    assert_eq!(Some("hunter2".to_owned()), loaded.password);
    assert_eq!(Some("admin".to_owned()), loaded.username);
}

#[tokio::test]
async fn stored_password_column_is_ciphertext_not_plaintext() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.download_clients();
    let created = repo.create(&sample("enc")).await.expect("create");

    let raw: Vec<u8> = sqlx::query("SELECT password_enc FROM download_clients WHERE id = ?1")
        .bind(created.id)
        .map(|row: sqlx::sqlite::SqliteRow| row.get::<Vec<u8>, _>("password_enc"))
        .fetch_one(storage.pool().read())
        .await
        .expect("raw select");

    assert_ne!(
        b"hunter2".as_slice(),
        raw.as_slice(),
        "password column must be encrypted, not plaintext",
    );
    assert!(
        !raw.windows(b"hunter2".len()).any(|w| w == b"hunter2"),
        "plaintext must not appear anywhere in the stored blob",
    );
}

#[tokio::test]
async fn subnet_client_round_trips_with_none_password() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.download_clients();
    let client = NewDownloadClient {
        name: "subnet".to_owned(),
        kind: DownloadClientKind::Qbittorrent,
        url: "http://127.0.0.1:8080".to_owned(),
        auth_kind: DownloadClientAuthKind::Subnet,
        username: None,
        password: None,
        path_mappings: Vec::new(),
        downloads_dir: None,
        enabled: true,
        created_at: 1,
    };
    let created = repo.create(&client).await.expect("create");
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(None, loaded.password);
    assert_eq!(None, loaded.username);
    assert_eq!(DownloadClientAuthKind::Subnet, loaded.auth_kind);
}

#[tokio::test]
async fn downloads_dir_round_trips_and_updates() {
    use super::DownloadClientUpdate;
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.download_clients();
    let mut input = sample("dldir");
    input.downloads_dir = Some("/mnt/host/downloads".to_owned());
    let created = repo.create(&input).await.expect("create");
    assert_eq!(
        Some("/mnt/host/downloads".to_owned()),
        created.downloads_dir
    );

    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(Some("/mnt/host/downloads".to_owned()), loaded.downloads_dir);

    let updated = repo
        .update(
            created.id,
            &DownloadClientUpdate {
                downloads_dir: Some("/mnt/host/music".to_owned()),
                ..Default::default()
            },
            1_000,
        )
        .await
        .expect("update")
        .expect("some");
    assert_eq!(Some("/mnt/host/music".to_owned()), updated.downloads_dir);

    let default_client = repo.create(&sample("nodir")).await.expect("create");
    assert_eq!(None, default_client.downloads_dir);
}

#[tokio::test]
async fn path_mappings_round_trip_through_storage() {
    use super::PathMappingPair;
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.download_clients();
    let mut input = sample("mapped");
    input.path_mappings = vec![
        PathMappingPair {
            remote: "/downloads".to_owned(),
            local: "/mnt/host/downloads".to_owned(),
        },
        PathMappingPair {
            remote: "/downloads/tv".to_owned(),
            local: "/mnt/host/tv".to_owned(),
        },
    ];
    let created = repo.create(&input).await.expect("create");
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(input.path_mappings, loaded.path_mappings);
}

#[tokio::test]
async fn default_path_mappings_are_empty() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.download_clients();
    let created = repo.create(&sample("default-map")).await.expect("create");
    assert!(
        created.path_mappings.is_empty(),
        "a client created with no mappings round-trips as empty",
    );
}

#[tokio::test]
async fn update_replaces_path_mappings_and_none_keeps_them() {
    use super::{DownloadClientUpdate, PathMappingPair};
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.download_clients();
    let created = repo.create(&sample("upd-map")).await.expect("create");
    let mappings = vec![PathMappingPair {
        remote: "/downloads".to_owned(),
        local: "/host".to_owned(),
    }];
    let updated = repo
        .update(
            created.id,
            &DownloadClientUpdate {
                path_mappings: Some(mappings.clone()),
                ..DownloadClientUpdate::default()
            },
            1_000,
        )
        .await
        .expect("update")
        .expect("some");
    assert_eq!(mappings, updated.path_mappings);
    // A None path_mappings on a later PATCH leaves the stored set intact.
    let kept = repo
        .update(
            created.id,
            &DownloadClientUpdate {
                name: Some("renamed".to_owned()),
                ..DownloadClientUpdate::default()
            },
            1_000,
        )
        .await
        .expect("update")
        .expect("some");
    assert_eq!(mappings, kept.path_mappings);
}

#[tokio::test]
async fn list_returns_every_client_oldest_first() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.download_clients();
    let first = repo.create(&sample("a")).await.expect("a");
    let second = repo.create(&sample("b")).await.expect("b");
    let listed = repo.list().await.expect("list");
    assert_eq!(vec![first, second], listed);
}

#[tokio::test]
async fn enabled_returns_only_enabled_rows_lowest_id_first() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.download_clients();
    let first = repo.create(&sample("a")).await.expect("a");
    repo.create(&NewDownloadClient {
        enabled: false,
        ..sample("off")
    })
    .await
    .expect("off");
    let unhealthy = repo.create(&sample("c")).await.expect("c");
    repo.update_health(
        unhealthy.id,
        &ClientVerdict::Unread {
            reason: "refused".to_owned(),
        },
        5,
    )
    .await
    .expect("health");
    let unhealthy = repo
        .by_id(unhealthy.id)
        .await
        .expect("by_id")
        .expect("the row");

    assert_eq!(
        vec![first, unhealthy],
        repo.enabled().await.expect("enabled"),
        "the disabled row is left out; the one stored unhealthy is kept",
    );
}

#[tokio::test]
async fn delete_removes_the_row() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.download_clients();
    let created = repo.create(&sample("d")).await.expect("create");
    repo.delete(created.id).await.expect("delete");
    assert_eq!(None, repo.by_id(created.id).await.expect("by_id"));
}

#[tokio::test]
async fn a_disabling_update_writes_while_the_client_has_open_grabs_and_leaves_them_open() {
    use super::{DownloadClientRecord, DownloadClientUpdate};
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.download_clients();
    let created = repo.create(&sample("busy")).await.expect("create");
    record_open_grab(&storage, created.id, "h-1").await;
    record_open_grab(&storage, created.id, "h-2").await;

    let result = repo
        .update(
            created.id,
            &DownloadClientUpdate {
                name: Some("renamed".to_owned()),
                enabled: Some(false),
                ..DownloadClientUpdate::default()
            },
            1_000,
        )
        .await;

    let expected = DownloadClientRecord {
        name: "renamed".to_owned(),
        enabled: false,
        ..created
    };
    assert!(
        matches!(&result, Ok(Some(record)) if *record == expected),
        "the disable writes every field it carries: {result:?}"
    );
    let open = storage
        .grab_history()
        .open_grabs()
        .await
        .expect("open grabs")
        .len();
    assert_eq!(2, open, "the disable leaves the client's grabs open");
}

#[tokio::test]
async fn delete_is_refused_while_the_client_has_open_grabs() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.download_clients();
    let created = repo.create(&sample("busy")).await.expect("create");
    record_open_grab(&storage, created.id, "h-1").await;

    let result = repo.delete(created.id).await;

    assert!(
        matches!(result, Err(StorageError::OpenGrabs(1))),
        "the delete is refused with the open-grab count: {result:?}"
    );
    let stored = repo.by_id(created.id).await.expect("by_id");
    assert_eq!(Some(created), stored, "a refused delete keeps the row");
}

#[tokio::test]
async fn an_update_that_does_not_disable_a_busy_client_writes() {
    use super::{DownloadClientRecord, DownloadClientUpdate};
    let cases = [
        (true, None),
        (true, Some(true)),
        (false, Some(true)),
        (false, Some(false)),
        (false, None),
    ];
    for (was_enabled, enabled) in cases {
        let TestStorage { storage, dir: _dir } = storage().await;
        let repo = storage.download_clients();
        let created = repo
            .create(&NewDownloadClient {
                enabled: was_enabled,
                ..sample("busy")
            })
            .await
            .expect("create");
        record_open_grab(&storage, created.id, "h-1").await;

        let updated = repo
            .update(
                created.id,
                &DownloadClientUpdate {
                    name: Some("renamed".to_owned()),
                    enabled,
                    ..DownloadClientUpdate::default()
                },
                1_000,
            )
            .await;

        let expected = DownloadClientRecord {
            name: "renamed".to_owned(),
            enabled: enabled.unwrap_or(was_enabled),
            ..created
        };
        assert!(
            matches!(&updated, Ok(Some(record)) if *record == expected),
            "enabled {was_enabled} -> {enabled:?} writes past the open grab: {updated:?}"
        );
    }
}

#[tokio::test]
async fn deleting_a_disabled_client_is_refused_by_its_open_grabs() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.download_clients();
    let created = repo
        .create(&NewDownloadClient {
            enabled: false,
            ..sample("parked")
        })
        .await
        .expect("create");
    record_open_grab(&storage, created.id, "h-1").await;

    let id = created.id;

    let result = repo.delete(id).await;

    assert!(
        matches!(result, Err(StorageError::OpenGrabs(1))),
        "a deleted client's grabs would retire as removed, so its delete is refused: \
             {result:?}"
    );
    assert_eq!(Some(created), repo.by_id(id).await.expect("by_id"));
}

#[tokio::test]
async fn a_delete_ignoring_open_grabs_removes_a_busy_client() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.download_clients();
    let created = repo.create(&sample("busy")).await.expect("create");
    record_open_grab(&storage, created.id, "h-1").await;

    repo.delete_ignoring_open_grabs(created.id)
        .await
        .expect("delete");

    assert_eq!(None, repo.by_id(created.id).await.expect("by_id"));
}

#[tokio::test]
async fn a_new_client_has_no_recorded_health() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.download_clients();
    let created = repo.create(&sample("fresh")).await.expect("create");
    assert_eq!(None, created.last_health_check_at);
    assert_eq!(None, created.health);
    assert_eq!(None, created.last_error);
}

fn unread(reason: &str) -> ClientVerdict {
    ClientVerdict::Unread {
        reason: reason.to_owned(),
    }
}

fn faulty(reason: &str) -> ClientVerdict {
    ClientVerdict::Faulty {
        reason: reason.to_owned(),
    }
}

fn silent(since: i64, checked_at: i64) -> UnreadRun {
    UnreadRun {
        since,
        checked_at,
        reason: "no answer".to_owned(),
    }
}

fn healthy_at(created: &DownloadClientRecord, at: i64) -> DownloadClientRecord {
    DownloadClientRecord {
        last_health_check_at: Some(at),
        health: Some(Health::Healthy),
        last_error: None,
        unread_since: None,
        ..created.clone()
    }
}

fn unhealthy_at(
    created: &DownloadClientRecord,
    at: i64,
    reason: &str,
    unread_since: Option<i64>,
) -> DownloadClientRecord {
    DownloadClientRecord {
        last_health_check_at: Some(at),
        health: Some(Health::Unhealthy),
        last_error: Some(reason.to_owned()),
        unread_since,
        ..created.clone()
    }
}

#[tokio::test]
async fn an_unread_client_is_unhealthy_since_its_first_failed_read() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.download_clients();
    let created = repo.create(&sample("dead")).await.expect("create");

    let first = repo.note_unread(created.id, &silent(100, 160)).await;
    let again = repo.note_unread(created.id, &silent(162, 222)).await;

    assert!(
        matches!((&first, &again), (Ok(true), Ok(false))),
        "an outage is written once: {first:?}, {again:?}"
    );
    assert_eq!(
        Some(unhealthy_at(&created, 160, "no answer", Some(100))),
        repo.by_id(created.id).await.expect("by_id"),
        "the client is unhealthy since its first failed read"
    );
}

#[tokio::test]
async fn answering_clears_an_unread_verdict_and_an_unprobed_one() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.download_clients();
    let new = repo.create(&sample("new")).await.expect("create");
    let back = repo.create(&sample("back")).await.expect("create");
    repo.note_unread(back.id, &silent(100, 160))
        .await
        .expect("the outage is written");

    let mut answered = Vec::new();
    for client in [&new, &back, &new, &back] {
        answered.push(
            repo.note_answered(client.id, 200)
                .await
                .expect("the read is noted"),
        );
    }

    assert_eq!(
        (
            vec![true, true, false, false],
            vec![healthy_at(&new, 200), healthy_at(&back, 200)],
        ),
        (answered, repo.list().await.expect("list")),
        "a new client and one that answers again are healthy; a healthy one is not \
             written again"
    );
}

#[tokio::test]
async fn answering_leaves_a_fault_a_test_found() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.download_clients();
    let created = repo.create(&sample("offline")).await.expect("create");
    repo.update_health(created.id, &faulty("off the network"), 100)
        .await
        .expect("the Test is stored");

    let written = repo
        .note_answered(created.id, 200)
        .await
        .expect("the read is noted");

    assert_eq!(
        (
            false,
            Some(unhealthy_at(&created, 100, "off the network", None))
        ),
        (written, repo.by_id(created.id).await.expect("by_id")),
        "a readable queue does not disprove what a Test found"
    );
}

#[tokio::test]
async fn a_test_with_no_answer_keeps_when_the_silence_began() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.download_clients();
    let tested_first = repo.create(&sample("tested first")).await.expect("create");
    let silent_first = repo.create(&sample("silent first")).await.expect("create");
    repo.note_unread(silent_first.id, &silent(100, 160))
        .await
        .expect("the outage is written");

    for client in [&tested_first, &silent_first] {
        repo.update_health(client.id, &unread("timed out"), 300)
            .await
            .expect("the Test is stored");
    }

    assert_eq!(
        vec![
            unhealthy_at(&tested_first, 300, "timed out", Some(300)),
            unhealthy_at(&silent_first, 300, "timed out", Some(100)),
        ],
        repo.list().await.expect("list"),
        "a Test starts a silence, and keeps the start of one under way"
    );
}

#[tokio::test]
async fn a_test_that_got_an_answer_ends_the_silence() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.download_clients();
    let passed = repo.create(&sample("passed")).await.expect("create");
    let faulted = repo.create(&sample("faulted")).await.expect("create");
    for client in [&passed, &faulted] {
        repo.note_unread(client.id, &silent(100, 160))
            .await
            .expect("the outage is written");
    }

    repo.update_health(passed.id, &ClientVerdict::Healthy, 300)
        .await
        .expect("the Test is stored");
    repo.update_health(faulted.id, &faulty("too old"), 300)
        .await
        .expect("the Test is stored");

    assert_eq!(
        vec![
            healthy_at(&passed, 300),
            unhealthy_at(&faulted, 300, "too old", None),
        ],
        repo.list().await.expect("list"),
        "either answer ends the silence"
    );
}

#[tokio::test]
async fn noting_a_disabled_client_writes_nothing() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.download_clients();
    let created = repo
        .create(&NewDownloadClient {
            enabled: false,
            ..sample("off")
        })
        .await
        .expect("create");

    let written = repo
        .note_unread(created.id, &silent(100, 160))
        .await
        .expect("the note runs");

    assert_eq!(
        (false, Some(created.clone())),
        (written, repo.by_id(created.id).await.expect("by_id")),
        "a client switched off meanwhile is no outage"
    );
}

#[tokio::test]
async fn update_with_none_password_keeps_the_stored_password() {
    use super::DownloadClientUpdate;
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.download_clients();
    let created = repo.create(&sample("keep")).await.expect("create");
    let updated = repo
        .update(
            created.id,
            &DownloadClientUpdate {
                name: Some("renamed".to_owned()),
                enabled: Some(false),
                ..DownloadClientUpdate::default()
            },
            1_000,
        )
        .await
        .expect("update")
        .expect("some");
    assert_eq!("renamed", updated.name);
    assert!(!updated.enabled);
    assert_eq!(Some("hunter2".to_owned()), updated.password);
    assert_eq!(Some("admin".to_owned()), updated.username);
}

#[tokio::test]
async fn update_with_some_password_rotates_it() {
    use super::DownloadClientUpdate;
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.download_clients();
    let created = repo.create(&sample("rotate")).await.expect("create");
    let updated = repo
        .update(
            created.id,
            &DownloadClientUpdate {
                password: Some("rotated-pw".to_owned()),
                ..DownloadClientUpdate::default()
            },
            1_000,
        )
        .await
        .expect("update")
        .expect("some");
    assert_eq!(Some("rotated-pw".to_owned()), updated.password);
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(Some("rotated-pw".to_owned()), loaded.password);
}

#[tokio::test]
async fn update_missing_row_returns_none() {
    use super::DownloadClientUpdate;
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.download_clients();
    let result = repo
        .update(9_999, &DownloadClientUpdate::default(), 1_000)
        .await
        .expect("update");
    assert_eq!(None, result);
}

#[tokio::test]
async fn update_debug_redacts_rotated_password() {
    use super::DownloadClientUpdate;
    let update = DownloadClientUpdate {
        password: Some("hunter2".to_owned()),
        ..DownloadClientUpdate::default()
    };
    let rendered = format!("{update:?}");
    assert!(
        !rendered.contains("hunter2"),
        "DownloadClientUpdate Debug leaked the password: {rendered}"
    );
    assert!(rendered.contains("<redacted>"));
}

#[tokio::test]
async fn with_update_is_the_row_update_would_store() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.download_clients();
    let created = repo.create(&sample("qbit")).await.expect("create");
    let update = DownloadClientUpdate {
        name: Some("renamed".to_owned()),
        url: Some("http://127.0.0.1:9090".to_owned()),
        username: Some("root".to_owned()),
        path_mappings: Some(vec![PathMappingPair {
            remote: "/downloads".to_owned(),
            local: "/srv/downloads".to_owned(),
        }]),
        downloads_dir: Some("/srv/downloads".to_owned()),
        enabled: Some(false),
        ..DownloadClientUpdate::default()
    };

    let unsaved = created.clone().with_update(&update);
    let stored = repo
        .update(created.id, &update, 1_000)
        .await
        .expect("update")
        .expect("some");

    assert_eq!(stored, unsaved);
    assert_eq!(
        Some("hunter2"),
        unsaved.password.as_deref(),
        "an omitted password keeps the stored one"
    );
}

#[tokio::test]
async fn with_update_is_the_row_update_would_store_for_credential_changes() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.download_clients();
    let cases = [
        (
            "rotated password",
            DownloadClientUpdate {
                password: Some("rotated".to_owned()),
                ..DownloadClientUpdate::default()
            },
        ),
        (
            "switch to subnet",
            DownloadClientUpdate {
                auth_kind: Some(DownloadClientAuthKind::Subnet),
                ..DownloadClientUpdate::default()
            },
        ),
        (
            "new login on a moved host",
            DownloadClientUpdate {
                url: Some("http://127.0.0.1:9090".to_owned()),
                auth_kind: Some(DownloadClientAuthKind::Password),
                username: Some("root".to_owned()),
                password: Some("fresh".to_owned()),
                ..DownloadClientUpdate::default()
            },
        ),
    ];
    for (case, update) in cases {
        let created = repo.create(&sample(case)).await.expect("create");

        let unsaved = created.clone().with_update(&update);
        let stored = repo
            .update(created.id, &update, 1_000)
            .await
            .expect("update")
            .expect("some");

        assert_eq!(stored, unsaved, "{case}");
    }
}

async fn record_open_grab(storage: &Storage, client_id: i64, external_id: &str) {
    storage
        .grab_history()
        .insert(&NewGrab {
            release_id: format!("rid-{external_id}"),
            title: "The.Matrix.1999.1080p.WEB-DL".to_owned(),
            indexer: None,
            download_client: client_id,
            external_id: Some(external_id.to_owned()),
            target: None,
            media_target: None,
            by: GrabbedBy::Cider,
            status: GrabStatus::Grabbed,
            grabbed_at: 1,
        })
        .await
        .expect("record grab");
}
