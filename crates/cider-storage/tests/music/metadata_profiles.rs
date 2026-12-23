use cider_core::{MetadataProfile, MetadataProfileKind, ReleaseType};
use cider_storage::repo::NewMetadataProfile;
use cider_storage::test_util::{TestStorage, at, storage};

#[tokio::test]
async fn metadata_profile_create_round_trips_by_id() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.metadata_profiles();
    let created = repo
        .create(&NewMetadataProfile {
            name: "Singles Only".to_owned(),
            kind: MetadataProfileKind::Standard,
            allowed_release_types: vec![ReleaseType::Single],
            created_at: at(5),
        })
        .await
        .expect("create");
    let loaded = repo.by_id(created.id).await.expect("by_id").expect("some");
    assert_eq!(created, loaded);
}

#[tokio::test]
async fn metadata_profile_list_includes_the_four_seeds_plus_created() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.metadata_profiles();
    repo.create(&NewMetadataProfile {
        name: "Extra".to_owned(),
        kind: MetadataProfileKind::None,
        allowed_release_types: Vec::new(),
        created_at: at(5),
    })
    .await
    .expect("create");
    let all = repo.list().await.expect("list");
    assert_eq!(
        vec!["Standard", "None", "Compilations", "Albums only", "Extra"],
        all.iter()
            .map(|profile| profile.name.as_str())
            .collect::<Vec<_>>(),
        "the four seeded profiles, then the created one",
    );
}

#[tokio::test]
async fn the_default_metadata_profile_is_albums_only_and_a_created_one_never_is() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.metadata_profiles();
    let created = repo
        .create(&NewMetadataProfile {
            name: "Created first".to_owned(),
            kind: MetadataProfileKind::Standard,
            allowed_release_types: vec![ReleaseType::Album],
            created_at: at(0),
        })
        .await
        .expect("create");

    let default = repo.default_profile().await.expect("the default profile");

    // The ids are the database's: the seed's differs between instances.
    assert_eq!(
        (
            MetadataProfile {
                id: default.id,
                name: "Albums only".to_owned(),
                kind: MetadataProfileKind::AlbumsOnly,
                allowed_release_types: vec![ReleaseType::Album],
                is_default: true,
                created_at: at(0),
            },
            MetadataProfile {
                id: created.id,
                name: "Created first".to_owned(),
                kind: MetadataProfileKind::Standard,
                allowed_release_types: vec![ReleaseType::Album],
                is_default: false,
                created_at: at(0),
            },
        ),
        (default.clone(), created),
        "the seeded Albums only profile is the default, a created profile is not",
    );
    assert_eq!(
        Some(default.clone()),
        repo.by_id(default.id).await.expect("by_id"),
        "the default reads back by its id with its mark",
    );
}

#[tokio::test]
async fn metadata_profile_update_replaces_allowed_release_types() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.metadata_profiles();
    let created = repo
        .create(&NewMetadataProfile {
            name: "Editable".to_owned(),
            kind: MetadataProfileKind::Standard,
            allowed_release_types: vec![ReleaseType::Album],
            created_at: at(5),
        })
        .await
        .expect("create");
    let updated = repo
        .update(
            created.id,
            &MetadataProfile {
                allowed_release_types: vec![ReleaseType::Album, ReleaseType::Compilation],
                ..created.clone()
            },
        )
        .await
        .expect("update")
        .expect("some");
    assert_eq!(
        vec![ReleaseType::Album, ReleaseType::Compilation],
        updated.allowed_release_types,
    );
}

#[tokio::test]
async fn metadata_profile_delete_removes_the_row() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.metadata_profiles();
    let created = repo
        .create(&NewMetadataProfile {
            name: "Doomed".to_owned(),
            kind: MetadataProfileKind::None,
            allowed_release_types: Vec::new(),
            created_at: at(5),
        })
        .await
        .expect("create");
    repo.delete(created.id).await.expect("delete");
    assert_eq!(None, repo.by_id(created.id).await.expect("by_id"));
}
