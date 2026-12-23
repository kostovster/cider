use cider_core::{GrabStatus, GrabTargetKind};

use crate::repo::blocklist::MatcherVersion;
use crate::repo::grab_history::test::{grab_on, targeted_grab_on};
use crate::repo::grab_target::GrabTarget;
use crate::storage::Storage;
use crate::test_util::{TestStorage, seed_title, storage};

async fn judged(
    storage: &Storage,
    album_id: i64,
    matcher_version: i64,
) -> Vec<(String, String, bool)> {
    storage
        .grab_history()
        .judged_releases(album_id, MatcherVersion::new(matcher_version))
        .await
        .expect("judged releases")
        .into_iter()
        .map(|judged| {
            (
                judged.release_id,
                judged.external_id.unwrap_or_default(),
                judged.imported,
            )
        })
        .collect()
}

#[tokio::test]
async fn judged_releases_are_the_albums_grabs_a_matcher_this_new_or_newer_stamped() {
    let TestStorage { storage, dir: _dir } = storage().await;
    seed_title(
        &storage,
        GrabTarget {
            kind: GrabTargetKind::Album,
            id: 7,
        },
    )
    .await;
    seed_title(
        &storage,
        GrabTarget {
            kind: GrabTargetKind::Album,
            id: 8,
        },
    )
    .await;
    seed_title(
        &storage,
        GrabTarget {
            kind: GrabTargetKind::Movie,
            id: 7,
        },
    )
    .await;
    let repo = storage.grab_history();
    let album = (GrabTargetKind::Album, 7);
    for (grab, stamp) in [
        (
            targeted_grab_on(1, "h-imported", GrabStatus::Imported, album),
            Some(2),
        ),
        (
            targeted_grab_on(1, "h-old", GrabStatus::Failed, album),
            Some(1),
        ),
        (
            targeted_grab_on(1, "h-unjudged", GrabStatus::Failed, album),
            None,
        ),
        (
            targeted_grab_on(
                1,
                "h-other-album",
                GrabStatus::Imported,
                (GrabTargetKind::Album, 8),
            ),
            Some(2),
        ),
        (
            targeted_grab_on(
                1,
                "h-movie",
                GrabStatus::Imported,
                (GrabTargetKind::Movie, 7),
            ),
            Some(2),
        ),
    ] {
        let external_id = grab.external_id.clone().expect("handle");
        let target_id = grab.media_target.expect("typed grab").id;
        repo.insert(&grab).await.expect("insert");
        if let Some(version) = stamp {
            repo.stamp_matcher_version(1, &external_id, target_id, MatcherVersion::new(version))
                .await
                .expect("stamp");
        }
    }

    assert_eq!(
        (
            vec![(
                "rid-h-imported-100".to_owned(),
                "h-imported".to_owned(),
                true
            )],
            vec![
                (
                    "rid-h-imported-100".to_owned(),
                    "h-imported".to_owned(),
                    true
                ),
                ("rid-h-old-100".to_owned(), "h-old".to_owned(), false),
            ],
        ),
        (judged(&storage, 7, 2).await, judged(&storage, 7, 1).await),
        "only album 7's grabs stamped by the asked matcher or a newer one are judged, each \
             saying whether it imported; another album's, a movie's and an unstamped grab never \
             are",
    );
}

#[tokio::test]
async fn a_matcher_stamp_skips_an_open_grab_another_album_and_another_clients_download() {
    let TestStorage { storage, dir: _dir } = storage().await;
    seed_title(
        &storage,
        GrabTarget {
            kind: GrabTargetKind::Album,
            id: 7,
        },
    )
    .await;
    seed_title(
        &storage,
        GrabTarget {
            kind: GrabTargetKind::Album,
            id: 8,
        },
    )
    .await;
    let repo = storage.grab_history();
    let album = (GrabTargetKind::Album, 7);
    let mut open = targeted_grab_on(1, "h-shared", GrabStatus::Grabbed, album);
    open.release_id = "rid-open".to_owned();
    for grab in [
        targeted_grab_on(1, "h-shared", GrabStatus::Imported, album),
        open,
        targeted_grab_on(
            1,
            "h-shared",
            GrabStatus::Failed,
            (GrabTargetKind::Album, 8),
        ),
        targeted_grab_on(2, "h-shared", GrabStatus::Failed, album),
    ] {
        repo.insert(&grab).await.expect("insert");
    }

    repo.stamp_matcher_version(1, "h-shared", 7, MatcherVersion::new(3))
        .await
        .expect("stamp");

    assert_eq!(
        (
            vec![("rid-h-shared-100".to_owned(), "h-shared".to_owned(), true)],
            Vec::new(),
        ),
        (judged(&storage, 7, 3).await, judged(&storage, 8, 3).await),
        "album 7's terminal grab on client 1's handle is stamped; the open grab on it, \
             album 8's grab on the same download and client 2's grab on the same handle \
             are not",
    );
}

#[tokio::test]
async fn a_verdict_stamped_by_id_marks_that_terminal_grab_alone() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let repo = storage.grab_history();
    let failed = repo
        .insert(&grab_on(1, "h-shared", GrabStatus::Failed, 100))
        .await
        .expect("insert");
    let sibling = repo
        .insert(&grab_on(1, "h-shared", GrabStatus::Failed, 200))
        .await
        .expect("insert");
    let open = repo
        .insert(&grab_on(1, "h-open", GrabStatus::Grabbed, 300))
        .await
        .expect("insert");

    for id in [failed.id, open.id, open.id + 1] {
        repo.stamp_matcher_version_of(id, MatcherVersion::new(3))
            .await
            .expect("stamp");
    }

    let mut stamped = Vec::new();
    for id in [failed.id, sibling.id, open.id] {
        stamped.push(
            sqlx::query_scalar::<_, Option<i64>>(
                "SELECT matcher_version FROM grab_history WHERE id = ?1",
            )
            .bind(id)
            .fetch_one(storage.pool().read())
            .await
            .expect("the stamp reads"),
        );
    }
    assert_eq!(
        vec![Some(3), None, None],
        stamped,
        "the terminal grab named is stamped; its sibling on the handle, an open grab \
             and an absent id are left as they are",
    );
}
