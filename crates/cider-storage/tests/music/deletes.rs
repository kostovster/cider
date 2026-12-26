use cider_core::{GrabTargetKind, MbId};
use cider_storage::test_util::{TestStorage, grab_rows, storage};
use cider_storage::{AlbumMerge, GrabTarget, NewAlbum, Storage};

use crate::common::{
    ALBUM_MB, ARTIST_MB, SECOND_ALBUM_MB, SECOND_ARTIST_MB, THIRD_ALBUM_MB, add_artist,
    album_target, artist_fixtures, mbid, new_album, new_artist, seed_album, seed_artist,
};

// An artist holding two albums, another artist holding one; each album has grab rows, as does a movie sharing the first album's id.
struct MusicGrabLibrary {
    doomed_artist: i64,
    doomed_albums: [i64; 2],
    rows: grab_rows::GrabRows,
}

async fn music_grab_library(storage: &Storage) -> MusicGrabLibrary {
    let (root, quality, metadata) = artist_fixtures(storage).await;
    let artists = storage.artists();
    let doomed_artist = artists
        .create(&new_artist(ARTIST_MB, "Radiohead", root, quality, metadata))
        .await
        .expect("the deleted artist")
        .id;
    let bystander_artist = artists
        .create(&new_artist(ALBUM_MB, "Portishead", root, quality, metadata))
        .await
        .expect("the bystander artist")
        .id;
    let first = seed_album(storage, doomed_artist, ALBUM_MB, "OK Computer").await;
    let second = seed_album(storage, doomed_artist, SECOND_ALBUM_MB, "Kid A").await;
    let bystander = seed_album(storage, bystander_artist, THIRD_ALBUM_MB, "Dummy").await;
    let rows = grab_rows::seed(
        storage,
        &[
            album_target(first),
            album_target(second),
            album_target(bystander),
            GrabTarget {
                kind: GrabTargetKind::Movie,
                id: first,
            },
        ],
    )
    .await;
    MusicGrabLibrary {
        doomed_artist,
        doomed_albums: [first, second],
        rows,
    }
}

#[tokio::test]
async fn an_artist_delete_that_fails_leaves_its_albums_grab_rows_as_they_were() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let library = music_grab_library(&storage).await;
    grab_rows::arm_delete_fault(&storage, "artists").await;
    let failed = storage
        .artists()
        .delete(library.doomed_artist)
        .await
        .is_err();
    let after_failure = grab_rows::read_back(&storage).await;
    grab_rows::clear_delete_fault(&storage, "artists").await;

    let _ = storage
        .artists()
        .delete(library.doomed_artist)
        .await
        .expect("the retried delete");

    assert_eq!(
        (
            true,
            library.rows.clone(),
            grab_rows::after_delete(library.rows, &library.doomed_albums.map(album_target)),
        ),
        (failed, after_failure, grab_rows::read_back(&storage).await),
        "an artist delete whose row delete fails retires and detaches nothing, in one \
         transaction with the delete; the retry does both",
    );
}

#[tokio::test]
async fn an_album_delete_that_fails_leaves_its_grab_rows_as_they_were() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let library = music_grab_library(&storage).await;
    let [doomed, _sibling] = library.doomed_albums;
    grab_rows::arm_delete_fault(&storage, "albums").await;
    let failed = storage.albums().delete(doomed).await.is_err();
    let after_failure = grab_rows::read_back(&storage).await;
    grab_rows::clear_delete_fault(&storage, "albums").await;

    let _ = storage
        .albums()
        .delete(doomed)
        .await
        .expect("the retried delete");

    assert_eq!(
        (
            true,
            library.rows.clone(),
            grab_rows::after_delete(library.rows, &[album_target(doomed)]),
        ),
        (failed, after_failure, grab_rows::read_back(&storage).await),
        "an album delete whose row delete fails retires and detaches nothing, in one \
         transaction with the delete; the retry does both",
    );
}

#[tokio::test]
async fn an_operator_album_delete_remembers_its_release_group_for_its_artist() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, quality, metadata) = artist_fixtures(&storage).await;
    let artist = storage
        .artists()
        .create(&new_artist(
            ARTIST_MB,
            "Pink Floyd",
            root,
            quality,
            metadata,
        ))
        .await
        .expect("artist")
        .id;
    let other = storage
        .artists()
        .create(&new_artist(
            SECOND_ARTIST_MB,
            "Gong",
            root,
            quality,
            metadata,
        ))
        .await
        .expect("other artist")
        .id;
    let animals = seed_album(&storage, artist, ALBUM_MB, "Animals").await;
    let untagged = storage
        .albums()
        .create(&NewAlbum {
            mb_id: None,
            ..new_album(artist, ALBUM_MB, "Untagged")
        })
        .await
        .expect("an album without a release group")
        .id;
    let meddle = seed_album(&storage, artist, SECOND_ALBUM_MB, "Meddle").await;
    let theirs = seed_album(&storage, other, THIRD_ALBUM_MB, "Camembert").await;
    for album in [animals, untagged, meddle, theirs] {
        let _ = storage
            .albums()
            .delete_by_operator(album)
            .await
            .expect("delete");
    }
    let again = seed_album(&storage, artist, ALBUM_MB, "Animals").await;
    let _ = storage
        .albums()
        .delete_by_operator(again)
        .await
        .expect("a second delete of the same release group");

    assert_eq!(
        (
            vec![mbid(SECOND_ALBUM_MB), mbid(ALBUM_MB)],
            vec![mbid(THIRD_ALBUM_MB)],
        ),
        (
            storage
                .albums()
                .deleted_release_groups(artist)
                .await
                .expect("the artist's deleted groups"),
            storage
                .albums()
                .deleted_release_groups(other)
                .await
                .expect("the other artist's deleted groups"),
        ),
        "each artist remembers the release groups of the albums the operator deleted once; \
         an album without one leaves nothing",
    );
}

#[tokio::test]
async fn a_plain_album_delete_remembers_no_release_group() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Pink Floyd").await;
    let animals = seed_album(&storage, artist, ALBUM_MB, "Animals").await;

    let _ = storage
        .albums()
        .delete(animals)
        .await
        .expect("a delete undoing an adoption's add");

    assert_eq!(
        (None, Vec::<MbId>::new()),
        (
            storage
                .albums()
                .by_id(animals)
                .await
                .expect("by_id")
                .map(|album| album.id),
            storage
                .albums()
                .deleted_release_groups(artist)
                .await
                .expect("the artist's deleted groups"),
        ),
        "a plain delete removes the album and records nothing of its release group",
    );
}

#[tokio::test]
async fn an_album_delete_that_fails_remembers_no_release_group() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let artist = seed_artist(&storage, ARTIST_MB, "Pink Floyd").await;
    let animals = seed_album(&storage, artist, ALBUM_MB, "Animals").await;
    grab_rows::arm_delete_fault(&storage, "albums").await;

    let failed = storage.albums().delete_by_operator(animals).await.is_err();

    assert_eq!(
        (true, Vec::<MbId>::new()),
        (
            failed,
            storage
                .albums()
                .deleted_release_groups(artist)
                .await
                .expect("the artist's deleted groups"),
        ),
        "a failed album delete remembers nothing, in one transaction with the delete",
    );
}

#[tokio::test]
async fn an_artist_delete_forgets_its_deleted_release_groups() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let (root, quality, metadata) = artist_fixtures(&storage).await;
    let pink_floyd = new_artist(ARTIST_MB, "Pink Floyd", root, quality, metadata);
    let artist = storage
        .artists()
        .create(&pink_floyd)
        .await
        .expect("artist")
        .id;
    let animals = seed_album(&storage, artist, ALBUM_MB, "Animals").await;
    let _ = storage
        .albums()
        .delete_by_operator(animals)
        .await
        .expect("delete album");

    let _ = storage
        .artists()
        .delete(artist)
        .await
        .expect("delete artist");
    let newcomer = storage
        .artists()
        .create(&pink_floyd)
        .await
        .expect("the newcomer")
        .id;

    assert_eq!(
        (artist, Vec::<MbId>::new()),
        (
            newcomer,
            storage
                .albums()
                .deleted_release_groups(newcomer)
                .await
                .expect("the newcomer's deleted groups"),
        ),
        "the artist taking the freed id inherits no deleted release group",
    );
}

async fn reads_removed(storage: &Storage, artist: &str, release_group: &str) -> bool {
    storage
        .albums()
        .is_removed(&mbid(artist), &mbid(release_group))
        .await
        .expect("whether the album was removed")
}

#[tokio::test]
async fn only_the_operators_artist_delete_records_the_artist_as_removed() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let fixtures = artist_fixtures(&storage).await;
    let deleted = add_artist(&storage, fixtures, ARTIST_MB, "Camo & Krooked").await;
    seed_album(&storage, deleted, ALBUM_MB, "Cross the Line").await;
    let rolled_back = add_artist(&storage, fixtures, SECOND_ARTIST_MB, "Rolled Back").await;
    seed_album(&storage, rolled_back, SECOND_ALBUM_MB, "Added and Removed").await;

    let _ = storage
        .artists()
        .delete_by_operator(deleted)
        .await
        .expect("the operator's delete");
    let _ = storage
        .artists()
        .delete(rolled_back)
        .await
        .expect("a delete undoing an add");

    assert_eq!(
        (true, false, None),
        (
            reads_removed(&storage, ARTIST_MB, ALBUM_MB).await,
            reads_removed(&storage, SECOND_ARTIST_MB, SECOND_ALBUM_MB).await,
            storage
                .artists()
                .by_id(deleted)
                .await
                .expect("by_id")
                .map(|artist| artist.id),
        ),
        "the operator's delete removes the artist and records it as removed, so every album \
         under it reads removed; any other artist delete records nothing",
    );
}

#[tokio::test]
async fn a_removed_artist_or_release_group_reads_removed_until_it_is_stored_again() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let fixtures = artist_fixtures(&storage).await;
    let artist = add_artist(&storage, fixtures, SECOND_ARTIST_MB, "Kept").await;
    let deleted = seed_album(&storage, artist, ALBUM_MB, "Deleted Album").await;
    let _ = storage
        .albums()
        .delete_by_operator(deleted)
        .await
        .expect("the operator's album delete");
    let rolled_back = seed_album(&storage, artist, SECOND_ALBUM_MB, "Added and Removed").await;
    let _ = storage
        .albums()
        .delete(rolled_back)
        .await
        .expect("a delete undoing an adoption's add");
    let gone = add_artist(&storage, fixtures, ARTIST_MB, "Gone").await;
    let _ = storage
        .artists()
        .delete_by_operator(gone)
        .await
        .expect("the operator's delete");
    let removed = (
        reads_removed(&storage, SECOND_ARTIST_MB, ALBUM_MB).await,
        reads_removed(&storage, SECOND_ARTIST_MB, SECOND_ALBUM_MB).await,
        reads_removed(&storage, SECOND_ARTIST_MB, THIRD_ALBUM_MB).await,
        reads_removed(&storage, ARTIST_MB, THIRD_ALBUM_MB).await,
    );

    seed_album(&storage, artist, ALBUM_MB, "Deleted Album").await;
    add_artist(&storage, fixtures, ARTIST_MB, "Gone").await;

    assert_eq!(
        (
            (true, false, false, true),
            (false, false),
            vec![mbid(ALBUM_MB)],
        ),
        (
            removed,
            (
                reads_removed(&storage, SECOND_ARTIST_MB, ALBUM_MB).await,
                reads_removed(&storage, ARTIST_MB, THIRD_ALBUM_MB).await,
            ),
            storage
                .albums()
                .deleted_release_groups(artist)
                .await
                .expect("the artist's deleted groups"),
        ),
        "the release group of an album the operator deleted and any album of an artist the \
         operator deleted read removed; a group whose album the scan removed again, or one \
         never deleted, does not, and only the operator's delete leaves a group for the \
         discography re-check to skip; and each reads removed no longer once the library \
         stores it again",
    );
}

#[tokio::test]
async fn an_unmarked_unmerged_release_group_row_never_reads_removed() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let fixtures = artist_fixtures(&storage).await;
    let artist = add_artist(&storage, fixtures, SECOND_ARTIST_MB, "Kept").await;
    // Written as a delete recorded before the operator's mark existed.
    sqlx::query("INSERT INTO deleted_release_groups (artist_id, mb_id) VALUES (?1, ?2)")
        .bind(artist)
        .bind(ALBUM_MB)
        .execute(storage.pool().write())
        .await
        .expect("an unmarked, unmerged row");

    assert_eq!(
        (false, vec![mbid(ALBUM_MB)]),
        (
            reads_removed(&storage, SECOND_ARTIST_MB, ALBUM_MB).await,
            storage
                .albums()
                .deleted_release_groups(artist)
                .await
                .expect("the artist's deleted groups"),
        ),
        "a release group recorded unmarked and unmerged does not read removed, while the \
         discography re-check still skips it",
    );
}

#[tokio::test]
async fn an_operator_deleted_release_group_reads_removed_for_another_credited_artist() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let fixtures = artist_fixtures(&storage).await;
    let holder = add_artist(&storage, fixtures, SECOND_ARTIST_MB, "Voltage").await;
    add_artist(&storage, fixtures, ARTIST_MB, "Shy FX").await;
    let album = seed_album(&storage, holder, ALBUM_MB, "Amazing").await;
    let _ = storage
        .albums()
        .delete_by_operator(album)
        .await
        .expect("the operator's album delete");

    assert!(
        reads_removed(&storage, ARTIST_MB, ALBUM_MB).await,
        "a release group whose album the operator deleted reads removed for every artist a \
         candidate can name, not only the artist the album was filed under",
    );
}

#[tokio::test]
async fn the_operators_delete_of_a_kept_album_also_removes_the_groups_merged_into_it() {
    let TestStorage { storage, dir: _dir } = storage().await;
    let fixtures = artist_fixtures(&storage).await;
    let artist = add_artist(&storage, fixtures, SECOND_ARTIST_MB, "Kept").await;
    let kept = seed_album(&storage, artist, ALBUM_MB, "Kept Album").await;
    let merged = seed_album(&storage, artist, SECOND_ALBUM_MB, "Listed Twice").await;
    storage
        .albums()
        .merge_into(AlbumMerge {
            kept,
            removed: merged,
        })
        .await
        .expect("merge");
    let after_merge = reads_removed(&storage, SECOND_ARTIST_MB, SECOND_ALBUM_MB).await;

    let _ = storage
        .albums()
        .delete_by_operator(kept)
        .await
        .expect("the operator's album delete");

    assert_eq!(
        (false, true, true),
        (
            after_merge,
            reads_removed(&storage, SECOND_ARTIST_MB, ALBUM_MB).await,
            reads_removed(&storage, SECOND_ARTIST_MB, SECOND_ALBUM_MB).await,
        ),
        "a merged group is no removal, and the operator's delete of the album kept removes \
         its own group and every group merged into it",
    );
}
