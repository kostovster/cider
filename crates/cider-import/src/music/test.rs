#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use jiff::Timestamp;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use cider_core::{
    Album, Artist, MbId, MediaType, ProfileLanguage, QualityProfile, QualityTier, ReleaseType,
    Track, TrackHistoryKind,
};
use cider_storage::test_util::{TestStorage, at, storage};
use cider_storage::{
    NewAlbum, NewArtist, NewQualityProfile, NewRootFolder, NewTrack, NewTrackFile, Storage,
};

use super::{
    AlbumClaim, AlbumContext, AlbumHomes, AlbumIdentity, CandidateTrack, Claim, FileSite, FoundBy,
    LandedTrack, LandingFolder, MATCHER_VERSION, MusicImportOutcome, SlotAgreement, SlotMatch,
    contested_tracks, length_matches, locate_audio_files, match_rescan_track, match_track_in_album,
    prune_vanished,
};
use crate::music::parse::MusicTags;

const REMIX_SINGLE: &str = "Choo Choo (Alligatorz Remix)";
const OTHER_RELEASE_GROUP: &str = "f0e1d2c3-b4a5-4968-8776-a5b4c3d2e1f0";

#[test]
fn the_matcher_version_is_thirteen() {
    assert_eq!(13, MATCHER_VERSION);
}

// The sweep retired the row the rescan read and a new file took its freed id before the rescan's prune ran: the prune must leave the live row alone.
#[tokio::test]
async fn prune_leaves_a_row_alone_when_its_id_now_names_another_file() {
    let TestStorage { storage, dir } = storage().await;
    let (album_id, track_id) = seed_track(&storage).await;
    let files = storage.track_files();
    // Never created, so the re-probe finds it gone on any build host.
    let gone = dir.path().join("gone.flac");
    let gone = gone.to_str().expect("utf8 path");
    let read = files
        .insert(&track_file(track_id, gone))
        .await
        .expect("the rescanned row is stored");
    assert!(
        files
            .delete_vanished(read.id, &read.path, track_id, at(5))
            .await
            .expect("the sweep retires the row first"),
        "precondition: the sweep's retirement matched",
    );
    let live = files
        .insert(&track_file(
            track_id,
            dir.path().join("live.flac").to_str().expect("utf8 path"),
        ))
        .await
        .expect("a new file lands");
    assert_eq!(read.id, live.id, "precondition: the freed id was reused");

    let pruned = prune_vanished(&storage, album_id, &read, at(10))
        .await
        .expect("prune");

    assert!(
        !pruned,
        "a row whose id now names another file matches nothing"
    );
    assert_eq!(
        Some(live),
        files.by_id(read.id).await.expect("by_id"),
        "the live row that reused the id stays",
    );
    // Deliberately partial: the insert-assigned `id` and the `track_id` the
    // read is keyed on are left out.
    let trail: Vec<_> = storage
        .track_history()
        .by_track(track_id)
        .await
        .expect("the track's history reads back")
        .into_iter()
        .map(|row| (row.kind, row.release_title, row.created_at))
        .collect();
    assert_eq!(
        vec![(
            TrackHistoryKind::Deleted,
            Some(format!("file disappeared outside cider: {gone}")),
            at(5),
        )],
        trail,
        "only the sweep's retirement is recorded",
    );
}

#[tokio::test]
async fn prune_leaves_a_file_back_on_disk_alone() {
    let TestStorage { storage, dir } = storage().await;
    let (album_id, track_id) = seed_track(&storage).await;
    let path = dir.path().join("01 - Airbag.flac");
    std::fs::write(&path, b"x").expect("the file is back on disk");
    let read = storage
        .track_files()
        .insert(&track_file(track_id, path.to_str().expect("utf8 path")))
        .await
        .expect("the rescanned row is stored");

    let pruned = prune_vanished(&storage, album_id, &read, at(10))
        .await
        .expect("prune");

    assert!(!pruned, "a file back on disk is not pruned");
    assert_eq!(
        Some(read.clone()),
        storage.track_files().by_id(read.id).await.expect("by_id"),
        "the row stays",
    );
    assert!(
        storage
            .track_history()
            .by_track(track_id)
            .await
            .expect("the track's history reads back")
            .is_empty(),
        "no disappearance is recorded for a file that is present",
    );
}

#[tokio::test]
async fn prune_leaves_a_file_whose_re_probe_errors_alone() {
    let TestStorage { storage, dir } = storage().await;
    let (album_id, track_id) = seed_track(&storage).await;
    // A regular file where the path needs a directory: the stat fails with
    // `NotADirectory`, not `NotFound`, even for root, which a permission
    // error would not stop.
    let blocker = dir.path().join("not-a-dir");
    std::fs::write(&blocker, b"x").expect("the blocker is written");
    let path = blocker.join("01 - Airbag.flac");
    let stat = std::fs::symlink_metadata(&path).expect_err("the path cannot stat");
    assert_ne!(
        std::io::ErrorKind::NotFound,
        stat.kind(),
        "precondition: the stat fails with something other than NotFound",
    );
    let read = storage
        .track_files()
        .insert(&track_file(track_id, path.to_str().expect("utf8 path")))
        .await
        .expect("the rescanned row is stored");

    let pruned = prune_vanished(&storage, album_id, &read, at(10))
        .await
        .expect("an unstattable file does not fail the prune");

    assert!(!pruned, "a file whose state is unknown is not pruned");
    assert_eq!(
        Some(read.clone()),
        storage.track_files().by_id(read.id).await.expect("by_id"),
        "the row stays",
    );
    assert!(
        storage
            .track_history()
            .by_track(track_id)
            .await
            .expect("the track's history reads back")
            .is_empty(),
        "no disappearance is recorded for a file whose state is unknown",
    );
}

fn track_file(track_id: i64, path: &str) -> NewTrackFile {
    NewTrackFile {
        track_id,
        path: path.to_owned(),
        size_bytes: 1,
        quality: Some(QualityTier::Flac),
        parsed: None,
        imported_at: at(1),
        grab_id: None,
    }
}

// Seed an artist with one album of one track; return the album and track ids.
async fn seed_track(storage: &Storage) -> (i64, i64) {
    let root = storage
        .root_folders()
        .create(&NewRootFolder {
            path: "/music".to_owned(),
            media_type: MediaType::Music,
            created_at: at(1),
        })
        .await
        .expect("root");
    let profile = storage
        .quality_profiles()
        .create(&NewQualityProfile {
            profile: QualityProfile {
                name: "Lossless".to_owned(),
                media_type: MediaType::Music,
                allowed: BTreeSet::from([QualityTier::Flac]),
                preferred_order: vec![QualityTier::Flac],
                upgrade_allowed: true,
                cutoff: QualityTier::Flac,
                language: ProfileLanguage::Any,
            },
            created_at: at(1),
        })
        .await
        .expect("profile");
    let metadata_profile_id = storage
        .metadata_profiles()
        .list()
        .await
        .expect("metadata profiles")
        .first()
        .expect("a seeded metadata profile")
        .id;
    let artist = storage
        .artists()
        .create(&NewArtist {
            mb_id: None,
            name: "Radiohead".to_owned(),
            sort_name: "Radiohead".to_owned(),
            country: None,
            genres: Vec::new(),
            metadata_profile_id,
            quality_profile_id: profile.id,
            root_folder_id: root.id,
            path: None,
            added_at: at(1),
        })
        .await
        .expect("artist");
    let album = storage
        .albums()
        .create(&NewAlbum {
            artist_id: artist.id,
            mb_id: None,
            title: "OK Computer".to_owned(),
            release_type: ReleaseType::Album,
            released_at: None,
            monitored: true,
        })
        .await
        .expect("album");
    let track = storage
        .tracks()
        .create(&NewTrack {
            album_id: album.id,
            mb_id: None,
            disc_number: 1,
            track_number: 1,
            title: "Airbag".to_owned(),
            duration_ms: None,
        })
        .await
        .expect("track");
    (album.id, track.id)
}

fn artist(mb: Option<&str>) -> Artist {
    Artist {
        id: 1,
        mb_id: mb.map(|m| MbId::try_from(m).expect("mbid")),
        name: "Various Artists".to_owned(),
        sort_name: "Various Artists".to_owned(),
        country: None,
        genres: Vec::new(),
        monitored: true,
        metadata_profile_id: 1,
        quality_profile_id: 1,
        root_folder_id: 1,
        path: None,
        added_at: Timestamp::from_second(1).expect("ts"),
        last_search_at: None,
        image_url: None,
        bio: None,
        bio_source_url: None,
    }
}

fn scheme_of(folder: &LandingFolder) -> Option<PathBuf> {
    match folder {
        LandingFolder::Scheme(folder) => Some(folder.clone()),
        LandingFolder::Home(_) => None,
    }
}

#[tokio::test]
async fn a_pass_keeps_the_folder_it_first_read_for_an_album_with_no_file() {
    let TestStorage { storage, dir: _db } = storage().await;
    let (album_id, _track_id) = seed_track(&storage).await;
    let album = storage
        .albums()
        .by_id(album_id)
        .await
        .expect("album reads")
        .expect("album");
    let context = AlbumContext {
        artist: storage
            .artists()
            .by_id(album.artist_id)
            .await
            .expect("artist reads")
            .expect("artist"),
        root: PathBuf::from("/music"),
        release_group_mbid: None,
    };
    let mut homes = AlbumHomes::default();
    let first = scheme_of(homes.of(&storage, &album, &context).await.expect("first"));
    storage
        .albums()
        .create(&NewAlbum {
            artist_id: album.artist_id,
            mb_id: None,
            title: "OK Computer".to_owned(),
            release_type: ReleaseType::Single,
            released_at: None,
            monitored: true,
        })
        .await
        .expect("sibling");

    let later = scheme_of(homes.of(&storage, &album, &context).await.expect("later"));
    let next_pass = scheme_of(
        AlbumHomes::default()
            .of(&storage, &album, &context)
            .await
            .expect("next pass"),
    );

    assert_eq!(
        (
            Some(PathBuf::from("/music/Radiohead/OK Computer")),
            Some(PathBuf::from("/music/Radiohead/OK Computer")),
            Some(PathBuf::from("/music/Radiohead/OK Computer [Album]")),
        ),
        (first, later, next_pass),
        "a sibling added mid-pass moves no later file of the pass; the next pass reads it",
    );
    storage.close().await;
}

#[tokio::test]
async fn locate_audio_files_filters_to_audio_extensions_sorted() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let album = dir.path().join("Album");
    std::fs::create_dir_all(&album).expect("mkdir");
    std::fs::write(album.join("01 - A.flac"), b"a").expect("a");
    std::fs::write(album.join("02 - B.mp3"), b"b").expect("b");
    std::fs::write(album.join("cover.jpg"), b"img").expect("jpg");
    std::fs::write(album.join("album.log"), b"log").expect("log");

    let found = locate_audio_files(&album).await.expect("scan");
    assert_eq!(
        vec![album.join("01 - A.flac"), album.join("02 - B.mp3")],
        found,
        "only the audio files, sorted; cover/log excluded",
    );
}

#[tokio::test]
async fn locate_audio_files_walks_every_subfolder_and_lists_no_symlink() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let album = dir.path().join("Album");
    let scans = album.join("CD2").join("Scans");
    let outside = dir.path().join("Outside");
    for folder in [&scans, &outside] {
        std::fs::create_dir_all(folder).expect("mkdir");
    }
    for file in [
        album.join("01 - A.flac"),
        album.join("CD2").join("01 - B.mp3"),
        scans.join("cover.jpg"),
        scans.join("02 - C.flac"),
        outside.join("03 - D.flac"),
    ] {
        std::fs::write(&file, b"audio").expect("write");
    }
    std::os::unix::fs::symlink(&outside, album.join("Linked")).expect("link folder");
    let linked_file = album.join("04 - E.flac");
    std::os::unix::fs::symlink(outside.join("03 - D.flac"), &linked_file).expect("link file");

    let found = (
        locate_audio_files(&album).await.expect("scan dir"),
        locate_audio_files(&album.join("01 - A.flac"))
            .await
            .expect("scan file"),
        locate_audio_files(&linked_file)
            .await
            .expect("scan linked file"),
    );

    assert_eq!(
        (
            vec![
                album.join("01 - A.flac"),
                album.join("CD2").join("01 - B.mp3"),
                scans.join("02 - C.flac"),
            ],
            vec![album.join("01 - A.flac")],
            Vec::<PathBuf>::new(),
        ),
        found,
        "every nested audio file, sorted; an audio content path is itself; a symlinked \
             folder is not entered and a symlinked file is never listed",
    );
}

#[tokio::test]
async fn an_audio_content_path_that_is_gone_is_the_source_missing() {
    let dir = tempfile::TempDir::new().expect("tempdir");

    let err = locate_audio_files(&dir.path().join("Gone"))
        .await
        .expect_err("a gone content path cannot be scanned");

    assert!(
        err.is_source_missing(),
        "a gone content path reads as the download gone: {err:?}"
    );
}

#[test]
fn outcome_album_and_landed_accessors() {
    let landed = LandedTrack {
        track_id: 3,
        disc: 1,
        track: 6,
        title: "T".to_owned(),
        artist: None,
        path: "/x.flac".to_owned(),
        source: "/x.flac".to_owned(),
        size_bytes: 1,
        quality: None,
    };
    let imported = MusicImportOutcome::Imported {
        album_id: 7,
        landed,
    };
    assert_eq!(Some(7), imported.album_id());
    assert_eq!(Some(3), imported.landed().map(|l| l.track_id));

    let nomatch = MusicImportOutcome::NoTrackMatch {
        source: "/y.flac".to_owned(),
    };
    assert_eq!(None, nomatch.album_id());
    assert_eq!(None, nomatch.landed());

    let conflict = MusicImportOutcome::Conflict {
        album_id: 9,
        source: "/s".to_owned(),
        destination: "/d".to_owned(),
    };
    assert_eq!(Some(9), conflict.album_id());
    assert!(conflict.landed().is_none(), "a conflict lands no track");

    let contested = MusicImportOutcome::ContestedSlot {
        album_id: 11,
        track_id: 5,
        source: "/c.flac".to_owned(),
        duration_ms: None,
        held: false,
    };
    assert_eq!(Some(11), contested.album_id());
    assert!(
        contested.landed().is_none(),
        "a yielded claim lands no track"
    );

    let elsewhere = MusicImportOutcome::RecordedOnAnotherAlbum {
        album_id: 13,
        source: "/e.flac".to_owned(),
    };
    assert_eq!(Some(13), elsewhere.album_id());
    assert!(
        elsewhere.landed().is_none(),
        "a file recorded on another album lands no track"
    );
}

fn standing(claims: &[&SlotMatch]) -> Vec<bool> {
    let contested = contested_tracks(
        claims
            .iter()
            .enumerate()
            .map(|(file, slot)| Claim::untitled(file, slot)),
    );
    (0..claims.len())
        .map(|file| !contested.contains(&file))
        .collect()
}

// Of twins (one title) on one track in the import the first stands, as
// written or decorated; a decorated claim of another title still makes
// them all yield.
#[test]
fn in_the_import_the_first_of_twins_stands() {
    let song = MusicTags {
        title: Some("Song (Remastered)".to_owned()),
        ..MusicTags::default()
    };
    let other = MusicTags {
        title: Some("Song (Mono)".to_owned()),
        ..MusicTags::default()
    };
    let decorated = SlotMatch::with_decorations(track(1, 2, "Song"), 1);
    let exact = SlotMatch::with_decorations(track(1, 2, "Song"), 0);
    let settle = |claims: &[(&SlotMatch, &MusicTags)]| {
        let contested = contested_tracks(
            claims
                .iter()
                .enumerate()
                .map(|(file, (slot, tags))| Claim::titled(file, slot, tags)),
        );
        (0..claims.len())
            .map(|file| !contested.contains(&file))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        (
            vec![true, false],
            vec![true, false],
            vec![false, false, false],
        ),
        (
            settle(&[(&decorated, &song), (&decorated, &song)]),
            settle(&[(&exact, &song), (&exact, &song)]),
            settle(&[
                (&decorated, &song),
                (&decorated, &song),
                (&decorated, &other)
            ]),
        ),
        "the first twin stands in the import, unless another title competes",
    );
}

fn track(disc: u16, number: u16, title: &str) -> Track {
    Track {
        id: i64::from(number),
        album_id: 1,
        mb_id: None,
        disc_number: disc,
        track_number: number,
        title: title.to_owned(),
        duration_ms: None,
    }
}

fn title_tags(track_number: Option<u16>, title: &str) -> MusicTags {
    MusicTags {
        track: track_number,
        title: Some(title.to_owned()),
        ..MusicTags::default()
    }
}

// MB records featured artists in the artist credit, not the title, so the fallback tie-break must strip the credit from both sides before comparing.
#[test]
fn feat_credit_titles_slot_onto_their_musicbrainz_title() {
    let cases: &[(&str, &str)] = &[
        ("Brave the Storm (feat. DJ Ivan6)", "Brave the Storm"),
        ("High Steppin (feat. DJ Ivan6)", "High Steppin"),
        ("Friday Night (feat. Panthurr & Jeff Kaale)", "Friday Night"),
        ("Intro (feat. Noumenom)", "Intro"),
        ("Pedestrian Flow (feat. DJ Dash)", "Pedestrian Flow"),
        (
            "Thru City Lights (feat. Mitchell Rivers)",
            "Thru City Lights",
        ),
        ("Brave the Storm (ft. DJ Ivan6)", "Brave the Storm"),
        ("Brave the Storm (featuring DJ Ivan6)", "Brave the Storm"),
        ("Brave the Storm feat. DJ Ivan6", "Brave the Storm"),
        ("High Steppin featuring DJ Ivan6", "High Steppin"),
    ];
    for &(file_title, slot_title) in cases {
        let slot = track(1, 3, slot_title);
        let candidates = [slot.clone()];
        assert_eq!(
            Some(slot),
            numbered(&candidates, 3, file_title),
            "the feat-tagged file {file_title:?} slots onto {slot_title:?}",
        );
    }
}

#[test]
fn feat_credit_titles_match_by_title_alone_when_no_track_number() {
    let slot = track(1, 4, "Intro");
    let candidates = [track(1, 1, "Opening"), slot.clone()];
    assert_eq!(
        Some(slot),
        by_title_alone(&candidates, "Intro (feat. Noumenom)"),
        "a feat-tagged file with no track number resolves by its stripped title",
    );
}

#[test]
fn a_non_feat_parenthetical_still_mismatches_the_bare_slot_title() {
    let candidates = [track(1, 2, "Song")];
    assert_eq!(
        None,
        match_track_in_album(
            &CandidateTrack::prepare(candidates.to_vec(), &BTreeSet::new()),
            1,
            Some(2),
            &title_tags(Some(2), "Song (Remix)")
        ),
        "a (Remix) title is a distinct track from the bare title",
    );
}

// Bare `ft` is the "Ft." (Fort) abbreviation, not a credit — stripping it would collapse two distinct Fort titles onto one string and false-match in the title-alone path.
#[test]
fn a_bare_ft_abbreviation_stays_distinct_in_the_title_alone_match() {
    let worth = track(1, 1, "Live in Ft. Worth");
    let candidates = [worth.clone(), track(1, 2, "Live in Ft. Wayne")];
    assert_eq!(
        Some(worth),
        by_title_alone(&candidates, "Live in Ft. Worth"),
        "the Fort abbreviation is preserved, so the two cities stay distinct",
    );
}

#[test]
fn a_post_feat_parenthetical_qualifier_does_not_match_the_studio_slot() {
    let candidates = [track(1, 1, "Song")];
    assert_eq!(
        None,
        match_track_in_album(
            &CandidateTrack::prepare(candidates.to_vec(), &BTreeSet::new()),
            1,
            Some(1),
            &title_tags(Some(1), "Song feat. X (Live)")
        ),
        "a live take with a feat credit is not the studio track",
    );
}

// Every title tag carries a recording-session suffix the MusicBrainz title lacks — one of them with letters in it.
#[test]
fn session_suffixed_titles_slot_onto_their_numbered_tracks() {
    let album = album_of(&[
        "At Peace With It",
        "My Favorites",
        "With My Thoughts",
        "Flute Mantra",
        "Weight Lifted",
        "Negative 3",
        "Nostalgical Pt 1",
        "Gotta Live With It",
        "Feel the Sound",
        "Breath & Breathe",
        "Take a Break Please",
        "Nostalgical Pt 2",
        "Let the Tension Go",
    ]);
    let tags = [
        "At Peace With It (120321_01)",
        "My Favorites (122021_TRC8)",
        "With My Thoughts (120721_01)",
        "Flute Mantra (120421_01)",
        "Weight Lifted (111321_02)",
        "Negative 3 (111421_01)",
        "Nostalgical Pt 1 (111421_03)",
        "Gotta Live With It (111421_04)",
        "Feel The Sound (113021_04)",
        "Breath & Breathe (111621_02)",
        "Take A Break Please (120421_02)",
        "Nostalgical Pt 2 (111521_02)",
        "Let The Tension Go (120321_02)",
    ];
    for (slot, file_title) in album.iter().zip(tags) {
        assert_eq!(
            Some(slot.clone()),
            numbered(&album, slot.track_number, file_title),
            "{file_title:?} slots onto track {} {:?}",
            slot.track_number,
            slot.title,
        );
    }
}

#[test]
fn a_trailing_credit_slots_onto_its_numbered_track() {
    let album = album_of(&[
        "Alpha Omega",
        "Goldikus",
        "Virgil",
        "Express Your Soul",
        "Sandcastles",
        "Still The Same",
        "Mercury",
        "Siamese Ghost",
        "Secret Handshake",
    ]);
    assert_eq!(
        Some(track(1, 8, "Siamese Ghost")),
        numbered(&album, 8, "Siamese Ghost (Rufige Kru vs Submotive)"),
        "the vs-credit suffix is a decoration at the file's own number",
    );
}

#[test]
fn a_decoration_on_either_side_slots_onto_the_numbered_track() {
    let cases: &[(&str, &str)] = &[
        ("Outroduction (with Chris Gill)", "Outroduction"),
        ("Encore [Bonus Track]", "Encore"),
        ("Song (Live) [Remastered]", "Song (Live)"),
        ("Song", "Song (2011 Remaster)"),
        ("Wrong Number", "Wrong Number [Bonus Track]"),
    ];
    for &(file_title, slot_title) in cases {
        let candidates = [track(1, 4, slot_title)];
        assert_eq!(
            Some(track(1, 4, slot_title)),
            numbered(&candidates, 4, file_title),
            "{file_title:?} slots onto {slot_title:?} at its own number",
        );
    }
}

// The contraction is expanded on both sides — the same words, so no similarity threshold is involved — and apostrophes fold away rather than splitting a word.
#[test]
fn contraction_and_apostrophe_spellings_slot_onto_their_numbered_track() {
    let cases: &[(&str, &str)] = &[
        ("I Don't Want To See You", "I Don\u{2019}t Wanna See You"),
        ("I Don\u{2019}t Wanna See You", "I Don't Want To See You"),
        ("Never Gonna Stop", "Never Going to Stop"),
        ("You Got To Move", "You Gotta Move"),
        ("Dont Stop", "Don't Stop"),
        ("Aint No Sunshine", "Ain\u{2019}t No Sunshine"),
        ("Breath and Breathe", "Breath & Breathe"),
    ];
    for &(file_title, slot_title) in cases {
        let candidates = [track(1, 9, slot_title)];
        assert_eq!(
            Some(track(1, 9, slot_title)),
            numbered(&candidates, 9, file_title),
            "{file_title:?} slots onto {slot_title:?}",
        );
    }
}

#[test]
fn a_title_leading_with_its_own_track_number_slots_onto_that_track() {
    let album = album_of(&["Pen Ar Bed", "Tough Times"]);
    assert_eq!(
        Some(track(1, 1, "Pen Ar Bed")),
        numbered(&album, 1, "01. Pen Ar Bed"),
        "the zero-padded track-number prefix is set aside",
    );
    assert_eq!(
        Some(track(1, 2, "Tough Times")),
        numbered(&album, 2, "2 - Tough Times"),
        "a dash-separated prefix is the same shape",
    );
}

#[test]
fn a_title_starting_with_its_number_still_matches_as_written() {
    let seconds = [track(1, 7, "7 Seconds")];
    assert_eq!(
        Some(track(1, 7, "7 Seconds")),
        numbered(&seconds, 7, "7 Seconds"),
        "the number is part of this title",
    );
}

#[test]
fn a_version_decoration_is_refused_at_the_right_number() {
    let cases: &[(&str, &str)] = &[
        ("Pen Ar Bed (Instrumental)", "Pen Ar Bed"),
        ("Pen Ar Bed (Live at Pohoda Festival 2017)", "Pen Ar Bed"),
        ("Pen Ar Bed (Four Tet Remix)", "Pen Ar Bed"),
        ("Pen Ar Bed (Radio Edit)", "Pen Ar Bed"),
        ("Pen Ar Bed (Acoustic)", "Pen Ar Bed"),
        ("Pen Ar Bed (Demo)", "Pen Ar Bed"),
        ("Pen Ar Bed (Original Club Mix)", "Pen Ar Bed"),
        ("Pen Ar Bed (Live) [Remastered]", "Pen Ar Bed"),
        ("01. Pen Ar Bed (Extended Mix)", "Pen Ar Bed"),
        ("Wrong Number", "Wrong Number (extended)"),
        ("Pen Ar Bed", "Pen Ar Bed (Instrumental)"),
    ];
    for &(file_title, slot_title) in cases {
        let candidates = [track(1, 1, slot_title)];
        assert_eq!(
            None,
            numbered(&candidates, 1, file_title),
            "{file_title:?} is a different recording from {slot_title:?}",
        );
    }
}

// "(Original Mix)" names the release's own primary recording — what an unmarked MusicBrainz title means — so it is set aside on either side despite the word "mix".
#[test]
fn the_original_mix_is_set_aside_as_the_primary_recording() {
    let cases: &[(&str, &str)] = &[
        ("Pen Ar Bed (Original Mix)", "Pen Ar Bed"),
        ("Pen Ar Bed", "Pen Ar Bed (Original Mix)"),
        ("Pen Ar Bed (Original Version)", "Pen Ar Bed"),
    ];
    for &(file_title, slot_title) in cases {
        let candidates = [track(1, 1, slot_title)];
        assert_eq!(
            Some(track(1, 1, slot_title)),
            numbered(&candidates, 1, file_title),
            "{file_title:?} is the primary recording {slot_title:?} names",
        );
    }
}

#[test]
fn a_version_word_inside_a_feat_credit_does_not_block_a_decoration() {
    let candidates = [track(1, 3, "Song")];
    assert_eq!(
        Some(track(1, 3, "Song")),
        numbered(&candidates, 3, "Song [Bonus] (feat. Live Crew)"),
        "the credit and the bonus note are both set aside",
    );
}

// The new fold is added beside it, never in place of it (an apostrophe elided vs a word break, `&` vs `+`) — including by title alone.
#[test]
fn titles_the_old_fold_equated_still_agree() {
    let cases: &[(&str, &str)] = &[
        ("Rice'n'Beans", "Rice 'n' Beans"),
        (
            "The Great Drum+Bass Swindle",
            "The Great Drum & Bass Swindle",
        ),
        ("What\u{2019}s Goin\u{2019}on", "What's Goin' On"),
    ];
    for &(file_title, slot_title) in cases {
        let candidates = [track(1, 3, slot_title)];
        assert_eq!(
            Some(track(1, 3, slot_title)),
            numbered(&candidates, 3, file_title),
            "{file_title:?} still slots onto {slot_title:?}",
        );
        assert_eq!(
            Some(track(1, 3, slot_title)),
            by_title_alone(&candidates, file_title),
            "{file_title:?} still matches {slot_title:?} by title alone",
        );
    }
}

#[test]
fn a_decorated_title_naming_another_track_is_refused_at_the_wrong_number() {
    let album = album_of(&["Siamese Ghost", "Secret Handshake"]);
    assert_eq!(
        None,
        numbered(&album, 2, "Siamese Ghost (Rufige Kru vs Submotive)"),
        "track 1's title at number 2 is refused, not moved",
    );
}

#[test]
fn a_leading_number_naming_another_track_is_refused() {
    let album = album_of(&["Pen Ar Bed", "Tough Times"]);
    assert_eq!(
        None,
        numbered(&album, 1, "02. Tough Times"),
        "a prefix naming track 2 does not land at track 1",
    );
}

#[test]
fn a_decorated_title_another_track_carries_as_written_renumbers_there() {
    let album = album_of(&["Intro", "Song", "Song (Bonus Track)"]);
    assert_eq!(
        Some(track(1, 3, "Song (Bonus Track)")),
        numbered(&album, 2, "Song (Bonus Track)"),
        "track 3 carries this title as written, so the file is track 3, not track 2",
    );
}

#[test]
fn a_decorated_title_another_track_matches_more_closely_is_refused() {
    let album = album_of(&["Intro", "Song", "Song (Bonus Track)"]);
    assert_eq!(
        None,
        numbered(&album, 2, "Song (Bonus Track) [2011 Remaster]"),
        "track 3 still matches with fewer decorations set aside",
    );
}

#[test]
fn a_decorated_title_lands_at_the_track_it_matches_most_closely() {
    let album = album_of(&["Intro", "Song", "Song (Bonus Track)"]);
    assert_eq!(
        Some(track(1, 3, "Song (Bonus Track)")),
        numbered(&album, 3, "Song (Bonus Track) [2011 Remaster]"),
        "the remaster note is set aside at track 3's own number",
    );
}

// A leading copy of the file's own track number counts as a decoration — so a decorated claim can settle against the other files of its set.
#[test]
fn a_numbered_match_reports_how_its_title_agreed() {
    let prepared = CandidateTrack::prepare(vec![track(1, 8, "Siamese Ghost")], &BTreeSet::new());
    let agreement = |tags: &MusicTags| {
        match_track_in_album(&prepared, 1, Some(8), tags).map(|slot| slot.agreement)
    };
    assert_eq!(
        Some(SlotAgreement::Exact),
        agreement(&title_tags(Some(8), "Siamese Ghost")),
        "the title as written",
    );
    assert_eq!(
        Some(SlotAgreement::Decorated),
        agreement(&title_tags(
            Some(8),
            "Siamese Ghost (Rufige Kru vs Submotive)"
        )),
        "a credit set aside",
    );
    assert_eq!(
        Some(SlotAgreement::Decorated),
        agreement(&title_tags(Some(8), "08. Siamese Ghost")),
        "the file's own leading track number set aside",
    );
    assert_eq!(
        Some(SlotAgreement::Exact),
        agreement(&MusicTags {
            track: Some(8),
            ..MusicTags::default()
        }),
        "an untitled file takes the slot on its number alone",
    );
}

#[test]
fn a_decorated_claim_yields_to_an_as_written_claim_on_its_track() {
    let exact = SlotMatch::with_decorations(track(1, 2, "Song"), 0);
    let decorated = SlotMatch::with_decorations(track(1, 2, "Song"), 1);
    assert_eq!(
        vec![false, true],
        standing(&[&decorated, &exact]),
        "the decorated claim yields and the as-written claim lands",
    );
}

#[test]
fn a_relocated_claim_yields_to_an_as_written_claim_on_its_track() {
    let candidates = CandidateTrack::prepare(
        vec![track(1, 1, "Song"), track(2, 2, "Other")],
        &BTreeSet::new(),
    );
    let relocated = match_track_in_album(&candidates, 1, Some(3), &title_tags(Some(3), "Other"))
        .expect("the file's number reaches 2-2 straight through");
    assert_eq!(SlotAgreement::Relocated, relocated.agreement);
    let exact = SlotMatch::exact(track(2, 2, "Other"));
    assert_eq!(
        vec![false, true],
        standing(&[&relocated, &exact]),
        "the relocated claim yields and the as-written claim lands",
    );
}

#[test]
fn a_relocated_claim_yields_to_a_decorated_claim_on_its_track() {
    let decorated = SlotMatch::with_decorations(track(1, 2, "Song"), 1);
    let relocated = SlotMatch {
        track: track(1, 2, "Song"),
        agreement: SlotAgreement::Relocated,
        found_by: FoundBy::Number,
    };
    assert_eq!(
        vec![false, true],
        standing(&[&relocated, &decorated]),
        "the relocated claim yields and the decorated claim at its own slot lands",
    );
}

// Counting straight through, a disc is as long as its highest track number, not its row count.
#[test]
fn straight_through_measures_a_disc_by_its_highest_track_number() {
    let candidates = CandidateTrack::prepare(
        vec![
            track(1, 1, "Song"),
            track(1, 3, "Third"),
            track(2, 1, "Other"),
        ],
        &BTreeSet::new(),
    );
    assert_eq!(
        Some(SlotMatch {
            track: track(2, 1, "Other"),
            agreement: SlotAgreement::Relocated,
            found_by: FoundBy::Number,
        }),
        match_track_in_album(
            &candidates,
            1,
            Some(4),
            &title_tags(Some(4), "Other (120321_01)")
        ),
        "file 4 lands on 2-1 past disc 1's three positions",
    );
}

fn renumbered(title: &str, held: &[i64]) -> Option<SlotMatch> {
    let tracks = vec![
        track(1, 1, "First"),
        track(1, 2, "Second"),
        track(1, 3, "Second"),
        track(1, 4, "Fourth"),
    ];
    match_track_in_album(
        &CandidateTrack::prepare(tracks, &held.iter().copied().collect()),
        1,
        Some(1),
        &title_tags(Some(1), title),
    )
}

#[test]
fn a_refused_numbered_file_is_renumbered_onto_the_track_its_title_names() {
    assert_eq!(
        Some(SlotMatch {
            track: track(1, 4, "Fourth"),
            agreement: SlotAgreement::Relocated,
            found_by: FoundBy::Title,
        }),
        renumbered("Fourth", &[]),
    );
}

#[test]
fn a_refused_numbered_file_is_never_renumbered_onto_a_filled_track() {
    assert_eq!(None, renumbered("Fourth", &[4]));
}

#[test]
fn a_title_two_tracks_share_renumbers_nothing() {
    assert_eq!(
        None,
        renumbered("Second", &[]),
        "neither track holds a file"
    );
    assert_eq!(None, renumbered("Second", &[2]), "one track holds a file");
}

#[test]
fn a_refused_numbered_file_is_renumbered_by_its_recording_id() {
    let recording =
        cider_core::MbId::try_from("00000000-0000-4000-8000-000000000003").expect("mbid");
    let third = Track {
        mb_id: Some(recording.clone()),
        ..track(1, 3, "Third")
    };
    let tags = MusicTags {
        recording_mbid: Some(recording),
        ..title_tags(Some(1), "Something Else")
    };
    assert_eq!(
        Some(SlotMatch {
            track: third.clone(),
            agreement: SlotAgreement::Relocated,
            found_by: FoundBy::Recording,
        }),
        match_track_in_album(
            &CandidateTrack::prepare(vec![track(1, 1, "First"), third], &BTreeSet::new()),
            1,
            Some(1),
            &tags,
        ),
    );
}

fn relocated_by_title(track_length: Option<i64>, file_length: Option<u64>) -> Option<SlotMatch> {
    let seventh = Track {
        duration_ms: track_length,
        ..track(1, 7, "Lay It Down Re-Smoked")
    };
    let tags = MusicTags {
        duration: file_length.map(Duration::from_millis),
        ..title_tags(Some(10), "Lay It Down Re-Smoked")
    };
    match_track_in_album(
        &CandidateTrack::prepare(vec![track(1, 1, "First"), seventh], &BTreeSet::new()),
        1,
        Some(10),
        &tags,
    )
}

fn relocated_onto_seventh(length: Option<i64>) -> SlotMatch {
    SlotMatch {
        track: Track {
            duration_ms: length,
            ..track(1, 7, "Lay It Down Re-Smoked")
        },
        agreement: SlotAgreement::Relocated,
        found_by: FoundBy::Title,
    }
}

#[test]
fn a_length_matches_its_track_within_two_seconds_and_is_unknown_without_both() {
    let stored = |ms: i64| Track {
        duration_ms: Some(ms),
        ..track(1, 1, "First")
    };
    let file = Some(Duration::from_secs(200));
    assert_eq!(
        Some(true),
        length_matches(file, &stored(202_000)),
        "exactly 2000 ms longer"
    );
    assert_eq!(
        Some(true),
        length_matches(file, &stored(198_000)),
        "exactly 2000 ms shorter"
    );
    assert_eq!(
        Some(false),
        length_matches(file, &stored(202_001)),
        "2001 ms apart"
    );
    assert_eq!(
        None,
        length_matches(None, &stored(200_000)),
        "the file's length unknown"
    );
    assert_eq!(
        None,
        length_matches(file, &track(1, 1, "First")),
        "the track's length unknown"
    );
}

#[test]
fn a_relocated_title_of_another_length_places_nothing() {
    assert_eq!(
        None,
        relocated_by_title(Some(407_000), Some(311_500)),
        "a title-only relocation onto a track of another length places nothing",
    );
}

#[test]
fn a_relocated_title_lands_within_the_length_tolerance() {
    assert_eq!(
        Some(relocated_onto_seventh(Some(200_000))),
        relocated_by_title(Some(200_000), Some(202_000)),
        "a 2 s gap still lands",
    );
    assert_eq!(
        None,
        relocated_by_title(Some(200_000), Some(202_001)),
        "a gap past 2 s places nothing",
    );
}

#[test]
fn a_relocated_title_of_unknown_length_still_lands() {
    assert_eq!(
        Some(relocated_onto_seventh(Some(407_000))),
        relocated_by_title(Some(407_000), None),
        "the file declares no length",
    );
    assert_eq!(
        Some(relocated_onto_seventh(None)),
        relocated_by_title(None, Some(311_500)),
        "the track has no length",
    );
}

#[test]
fn a_renumbered_title_of_another_length_places_nothing() {
    let fourth = Track {
        duration_ms: Some(200_000),
        ..track(1, 4, "Fourth")
    };
    let tags = MusicTags {
        duration: Some(Duration::from_secs(260)),
        ..title_tags(Some(1), "Fourth")
    };
    assert_eq!(
        None,
        match_track_in_album(
            &CandidateTrack::prepare(vec![track(1, 1, "First"), fourth], &BTreeSet::new()),
            1,
            Some(1),
            &tags,
        ),
        "a title-only renumbering onto a track of another length places nothing",
    );
}

fn two_hundred_seconds(slot_title: &str) -> Track {
    Track {
        duration_ms: Some(200_000),
        ..track(1, 2, slot_title)
    }
}

fn lands_by_length(
    slot_title: &str,
    other: &str,
    file_title: &str,
    length: Option<u64>,
) -> Option<SlotMatch> {
    let candidates = CandidateTrack::prepare(
        vec![track(1, 1, other), two_hundred_seconds(slot_title)],
        &BTreeSet::new(),
    );
    let tags = MusicTags {
        duration: length.map(Duration::from_millis),
        ..title_tags(Some(2), file_title)
    };
    match_track_in_album(&candidates, 1, Some(2), &tags)
}

#[test]
fn a_one_letter_typo_lands_at_the_tracks_length() {
    assert_eq!(
        Some(SlotMatch::with_decorations(two_hundred_seconds("Know"), 1)),
        lands_by_length("Know", "First", "Knows", Some(201_999)),
    );
}

#[test]
fn a_placeholder_slot_takes_a_file_of_its_length() {
    assert_eq!(
        Some(SlotMatch::with_decorations(
            two_hundred_seconds("[untitled]"),
            1
        )),
        lands_by_length("[untitled]", "First", "Hidden", Some(198_000)),
    );
}

#[test]
fn a_one_letter_typo_off_the_tracks_length_is_refused() {
    assert_eq!(
        None,
        lands_by_length("Know", "First", "Knows", Some(202_001))
    );
}

#[test]
fn a_one_letter_typo_of_unknown_length_is_refused() {
    assert_eq!(None, lands_by_length("Know", "First", "Knows", None));
}

#[test]
fn a_remixer_credit_on_the_track_lands_at_its_length() {
    let slot = "Warm & Easy (Leo Zero Instrumental)";
    let cases: &[(&str, u64, &str)] = &[
        (
            "Warm & Easy - Instrumental",
            200_000,
            "the spaced-dash qualifier names the version the credited group names",
        ),
        (
            "Warm & Easy (Instrumental)",
            201_500,
            "a bracketed qualifier reads alike",
        ),
        (
            "Warm & Easy (Zero Instrumental)",
            200_000,
            "the file's group may carry part of the credit",
        ),
    ];
    for &(file, length, why) in cases {
        assert_eq!(
            Some(SlotMatch::with_decorations(two_hundred_seconds(slot), 1)),
            lands_by_length(slot, "Warm & Easy", file, Some(length)),
            "{why}",
        );
    }
}

#[test]
fn a_fuller_remixer_credit_on_the_file_lands_at_the_tracks_length() {
    let cases: &[(&str, &str)] = &[
        ("Back 2 Love (Minx remix)", "Back 2 Love (DJ Minx Remix)"),
        (
            "Fuck Dub (Baby Mammoth mix 1)",
            "Fuck Dub (Baby Mammoth Mix Nr. 1)",
        ),
        (
            "Take 'em On (T Power remix)",
            "Take 'Em On (T Power Remix Ft Zoe Theodorou)",
        ),
        (
            "Sabor Tropical (Sabo feat. Dario Boente Remix)",
            "Sabor Tropical (DJ Sabo ft. Dario Boente Remix)",
        ),
    ];
    for &(slot, file) in cases {
        assert_eq!(
            Some(SlotMatch::with_decorations(two_hundred_seconds(slot), 1)),
            lands_by_length(slot, "First", file, Some(200_039)),
            "{file:?} lands on {slot:?}",
        );
    }
}

#[test]
fn a_remixer_credit_needs_the_same_version_words_and_the_tracks_length() {
    let cases: &[(&str, &str, Option<u64>, &str)] = &[
        (
            "Warm & Easy (Leo Zero Remix)",
            "Warm & Easy - Instrumental",
            Some(200_000),
            "the track names another version",
        ),
        (
            "Warm & Easy (Leo Zero Instrumental Dub)",
            "Warm & Easy - Instrumental",
            Some(200_000),
            "the track's group adds a version word",
        ),
        (
            "Warm & Easy (Leo Zero Instrumental)",
            "Warm & Easy - Instrumental Dub",
            Some(200_000),
            "the file names a version word the track lacks",
        ),
        (
            "Warm & Easy (Leo Zero Instrumental)",
            "Warm & Easy (Bob Instrumental)",
            Some(200_000),
            "each credits someone the other does not",
        ),
        (
            "Warm & Easy (Remix)",
            "Warm & Easy (Leo Zero Instrumental)",
            Some(200_000),
            "the file's fuller credit names another version",
        ),
        (
            "Warm & Easy (Zero Instrumental)",
            "Warm & Easy (Leo Zero Instrumental)",
            Some(202_001),
            "the file's fuller credit is more than 2 s off the track",
        ),
        (
            "Warm & Easy (Leo Zero Instrumental)",
            "Cold & Hard - Instrumental",
            Some(200_000),
            "the titles before the qualifiers differ",
        ),
        (
            "Warm & Easy (Leo Zero Original Mix)",
            "Warm & Easy - Original Mix",
            Some(200_000),
            "a qualifier naming the primary recording names no version",
        ),
        (
            "Warm & Easy (Leo Zero Instrumental)",
            "Warm & Easy - Instrumental",
            Some(202_001),
            "the lengths are more than 2 s apart",
        ),
        (
            "Warm & Easy (Leo Zero Instrumental)",
            "Warm & Easy - Instrumental",
            None,
            "the file's length is unknown",
        ),
    ];
    for &(slot, file, length, why) in cases {
        assert_eq!(
            None,
            lands_by_length(slot, "Warm & Easy", file, length),
            "{why}"
        );
    }
    assert_eq!(
        None,
        lands_by_length(
            "Warm & Easy (Leo Zero)",
            "First",
            "Warm & Easy (Zero)",
            Some(200_000)
        ),
        "a shorter credit naming no version is no remixer credit",
    );
}

#[test]
fn a_title_another_track_carries_is_renumbered_not_approximated() {
    assert_eq!(
        Some(SlotMatch {
            track: track(1, 1, "Hidden"),
            agreement: SlotAgreement::Relocated,
            found_by: FoundBy::Title,
        }),
        lands_by_length("[untitled]", "Hidden", "Hidden", Some(200_000)),
    );
}

#[test]
fn competing_decorated_claims_on_one_track_all_yield() {
    let radio = SlotMatch::with_decorations(track(1, 2, "Song"), 1);
    let remaster = SlotMatch::with_decorations(track(1, 2, "Song"), 1);
    assert_eq!(
        vec![false, false],
        standing(&[&radio, &remaster]),
        "both competing decorated claims yield",
    );
}

#[test]
fn in_the_import_a_lone_decorated_claim_and_as_written_claims_stand() {
    let decorated = SlotMatch::with_decorations(track(1, 3, "Other"), 2);
    let first = SlotMatch::with_decorations(track(1, 2, "Song"), 0);
    let second = SlotMatch::with_decorations(track(1, 2, "Song"), 0);
    assert_eq!(
        vec![true; 3],
        standing(&[&decorated, &first, &second]),
        "nothing is contested in the import",
    );
}

// Including near-misses a Jaro-Winkler floor low enough for "Want To" / "Wanna" (0.91) would accept, and two titles that each name a different version.
#[test]
fn a_clearly_different_title_at_the_right_number_stays_refused() {
    let cases: &[(&str, &str)] = &[
        ("Paranoid Android", "Airbag"),
        ("Blues", "Blue Sky"),
        ("The One", "The Tune"),
        ("Introlude", "Intro"),
        ("Touch Down, Pt. II", "Touch Down, Pt. I"),
        ("Live in Ft. Wayne", "Live in Ft. Worth"),
        ("Song (Live)", "Song (Acoustic)"),
        ("Mother VIP (vocal mix)", "Mother"),
    ];
    for &(file_title, slot_title) in cases {
        let candidates = [track(1, 5, slot_title)];
        assert_eq!(
            None,
            numbered(&candidates, 5, file_title),
            "{file_title:?} is not {slot_title:?}",
        );
    }
}

#[test]
fn a_title_spaced_differently_names_its_track() {
    for (file_title, slot_title) in [
        ("Greensand", "Green Sand"),
        ("Green Sand", "Greensand"),
        ("Nowhere", "No Where"),
        ("No Where", "Nowhere"),
        ("Blade Runner 2049", "Blade Runner2049"),
        ("Latin1/4", "Latin 1/4"),
    ] {
        let slot = track(1, 3, slot_title);
        let candidates = [track(1, 1, "Opening"), slot.clone()];
        for number in [Some(3), None] {
            assert_eq!(
                Some(SlotMatch {
                    track: slot.clone(),
                    agreement: SlotAgreement::Decorated,
                    found_by: placed_by(number),
                }),
                claim_on(&candidates, number, file_title),
                "{file_title:?} numbered {number:?} names {slot_title:?}",
            );
        }
    }
}

#[test]
fn a_named_remix_qualifier_reads_as_its_mix() {
    for (file_title, slot_title) in [
        ("X (Y Remix)", "X (Y Mix)"),
        ("X (Y Mix)", "X (Y Remix)"),
        ("Choo Choo (Alligatorz Mix)", "Choo Choo - Alligatorz Remix"),
    ] {
        let slot = track(1, 2, slot_title);
        let candidates = [track(1, 1, "Opening"), slot.clone()];
        for number in [Some(2), None] {
            assert_eq!(
                Some(SlotMatch {
                    track: slot.clone(),
                    agreement: SlotAgreement::Decorated,
                    found_by: placed_by(number),
                }),
                claim_on(&candidates, number, file_title),
                "{file_title:?} numbered {number:?} names {slot_title:?}",
            );
        }
    }
}

#[test]
fn a_tracklist_holding_both_variants_refuses_a_variant_file() {
    for (file_title, variant, as_written) in [
        ("Greensand", "Green Sand", "Greensand"),
        ("X (Y Remix)", "X (Y Mix)", "X (Y Remix)"),
    ] {
        let candidates = [track(1, 3, variant), track(1, 5, as_written)];
        for number in [Some(3), None] {
            assert_eq!(
                None,
                claim_on(&candidates, number, file_title),
                "{file_title:?} numbered {number:?} names both {variant:?} and {as_written:?}",
            );
        }
    }
}

#[test]
fn a_title_as_written_at_its_own_slot_lands_beside_its_variant() {
    let as_written = track(1, 5, "Greensand");
    let candidates = [track(1, 3, "Green Sand"), as_written.clone()];
    assert_eq!(
        Some(SlotMatch::exact(as_written)),
        claim_on(&candidates, Some(5), "Greensand"),
        "the number and the title as written agree",
    );
}

#[test]
fn a_variant_title_never_renumbers_a_file() {
    let candidates = [track(1, 3, "Opening"), track(1, 5, "Green Sand")];
    assert_eq!(
        None,
        claim_on(&candidates, Some(3), "Greensand"),
        "a variant of track 5's title leaves the file at 3 unmatched",
    );
}

#[test]
fn titles_naming_another_version_are_no_variants() {
    for (file_title, slot_title) in [
        ("X (Z Remix)", "X (Y Remix)"),
        ("X - Live", "X (Remix)"),
        ("Greens And", "Green Sand"),
        ("X (Y Remixed)", "X (Y Remix)"),
        ("X (Mix)", "X (Remix)"),
    ] {
        let candidates = [track(1, 1, "Opening"), track(1, 2, slot_title)];
        for number in [Some(2), None] {
            assert_eq!(
                None,
                claim_on(&candidates, number, file_title),
                "{file_title:?} numbered {number:?} is not {slot_title:?}",
            );
        }
    }
}

#[test]
fn a_dashed_qualifier_reads_as_its_bracketed_form() {
    for (file_title, slot_title, agrees) in [
        (
            "Choo Choo (Alligatorz Remix)",
            "Choo Choo - Alligatorz Remix",
            true,
        ),
        (
            "Choo Choo - Alligatorz Remix",
            "Choo Choo (Alligatorz Remix)",
            true,
        ),
        ("Artist - Song", "Artist - Song", true),
        ("Choo Choo - Alligatorz Remix", "Choo Choo", false),
        (
            "Choo Choo (Alligatorz Remix)",
            "Choo Choo - Other Remix",
            false,
        ),
        ("Artist - Song", "Artist", false),
    ] {
        let slot = track(1, 1, slot_title);
        let candidates = [slot.clone(), track(1, 2, "Closing")];
        for number in [Some(1), None] {
            assert_eq!(
                agrees.then(|| SlotMatch::exact(slot.clone()).found_by(placed_by(number))),
                claim_on(&candidates, number, file_title),
                "{file_title:?} numbered {number:?} {} {slot_title:?}",
                if agrees {
                    "agrees with"
                } else {
                    "stays apart from"
                },
            );
        }
    }
}

#[test]
fn a_version_word_mix_qualifier_is_no_named_remix() {
    for (file_title, slot_title) in [
        ("X (Extended Remix)", "X (Extended Mix)"),
        ("X (Dub Remix)", "X (Dub Mix)"),
        ("X (Instrumental Mix)", "X (Instrumental Remix)"),
        ("X - Vocal Remix", "X (Vocal Mix)"),
    ] {
        let candidates = [track(1, 1, "Opening"), track(1, 2, slot_title)];
        for number in [Some(2), None] {
            assert_eq!(
                None,
                claim_on(&candidates, number, file_title),
                "{file_title:?} numbered {number:?} names no one, so is not {slot_title:?}",
            );
        }
    }
}

#[test]
fn variants_keep_one_letter_words_numbers_and_the_title_before_a_qualifier() {
    for (file_title, slot_title) in [
        ("A Live", "Alive"),
        ("The M", "Them"),
        ("Part 12", "Part 1 2"),
        ("Song 1 2", "Song 12"),
        ("X (Y Z Remix)", "X Y (Z Mix)"),
        ("X (Y Remix)", "W (Y Mix)"),
    ] {
        let candidates = [track(1, 1, "Opening"), track(1, 2, slot_title)];
        for number in [Some(2), None] {
            assert_eq!(
                None,
                claim_on(&candidates, number, file_title),
                "{file_title:?} numbered {number:?} is not {slot_title:?}",
            );
        }
    }
}

#[test]
fn a_title_reading_alike_two_tracks_is_refused_on_every_title_path() {
    let candidates = [
        track(1, 3, "Opening"),
        track(1, 5, "Greensand"),
        track(1, 7, "Green Sand"),
    ];
    for number in [Some(3), Some(9), None] {
        assert_eq!(
            None,
            claim_on(&candidates, number, "Greensand"),
            "`Greensand` numbered {number:?} names both tracks 5 and 7",
        );
    }
}

#[test]
fn a_variant_title_whose_decorated_twin_is_listed_elsewhere_is_refused() {
    for (file_title, variant, decorated_twin) in [
        ("X (Y Remix)", "X (Y Mix)", "X (Y Remix) (Bonus Track)"),
        ("Greensand", "Green Sand", "Greensand (Remastered)"),
    ] {
        let candidates = [track(1, 3, variant), track(1, 12, decorated_twin)];
        for number in [Some(3), Some(12), None] {
            assert_eq!(
                None,
                claim_on(&candidates, number, file_title),
                "{file_title:?} numbered {number:?} names both {variant:?} and {decorated_twin:?}",
            );
        }
    }
}

#[test]
fn a_title_naming_two_tracks_lands_by_its_recording_id() {
    let recording = MbId::try_from("00000000-0000-4000-8000-000000000003")
        .expect("the recording id is a valid mbid");
    let green_sand = Track {
        mb_id: Some(recording.clone()),
        ..track(1, 3, "Green Sand")
    };
    let candidates = CandidateTrack::prepare(
        vec![
            track(1, 1, "Opening"),
            green_sand.clone(),
            track(1, 5, "Greensand"),
        ],
        &BTreeSet::new(),
    );
    for number in [1, 3, 9] {
        let tags = MusicTags {
            recording_mbid: Some(recording.clone()),
            ..title_tags(Some(number), "Greensand")
        };
        assert_eq!(
            Some(SlotMatch {
                track: green_sand.clone(),
                agreement: SlotAgreement::Relocated,
                found_by: FoundBy::Recording,
            }),
            match_track_in_album(&candidates, 1, Some(number), &tags),
            "`Greensand` numbered {number} carries track 3's recording id, so it lands there",
        );
    }
}

#[test]
fn an_unnumbered_title_naming_two_tracks_stays_unmatched_despite_its_recording_id() {
    let recording = MbId::try_from("00000000-0000-4000-8000-000000000003")
        .expect("the recording id is a valid mbid");
    let candidates = CandidateTrack::prepare(
        vec![
            track(1, 1, "Opening"),
            Track {
                mb_id: Some(recording.clone()),
                ..track(1, 3, "Green Sand")
            },
            track(1, 5, "Greensand"),
        ],
        &BTreeSet::new(),
    );
    let tags = MusicTags {
        recording_mbid: Some(recording),
        ..title_tags(None, "Greensand")
    };
    assert_eq!(
        None,
        match_track_in_album(&candidates, 1, None, &tags),
        "an unnumbered `Greensand` is placed by its title alone, which names tracks 3 and 5",
    );
}

#[test]
fn a_title_naming_two_tracks_lands_as_written_at_its_straight_through_track() {
    let greensand = track(2, 1, "Greensand");
    let candidates = [
        track(1, 1, "Green Sand"),
        track(1, 2, "Opening"),
        greensand.clone(),
    ];
    assert_eq!(
        Some(SlotMatch {
            track: greensand,
            agreement: SlotAgreement::Relocated,
            found_by: FoundBy::Number,
        }),
        claim_on(&candidates, Some(3), "Greensand"),
        "`Greensand` numbered 3 reaches 2-1 `Greensand` straight through and lands there",
    );
}

#[test]
fn a_decorated_twin_names_only_the_spelling_it_decorates() {
    for (file_title, decorated_twin) in [
        ("Green Sand", "Greensand (Remastered)"),
        ("X (Y Mix)", "X (Y Remix) (Bonus Track)"),
    ] {
        let named = track(1, 3, file_title);
        let candidates = [
            track(1, 1, "Opening"),
            named.clone(),
            track(1, 12, decorated_twin),
        ];
        for (number, agreement) in [
            (Some(1), SlotAgreement::Relocated),
            (Some(12), SlotAgreement::Relocated),
            (None, SlotAgreement::Exact),
        ] {
            assert_eq!(
                Some(SlotMatch {
                    track: named.clone(),
                    agreement,
                    found_by: FoundBy::Title,
                }),
                claim_on(&candidates, number, file_title),
                "{file_title:?} numbered {number:?} names only track 3, not {decorated_twin:?}",
            );
        }
    }
}

#[test]
fn title_alone_refuses_a_variant_when_another_disc_holds_the_other_form() {
    for (file_title, disc_one, disc_two) in [
        ("Greensand", "Green Sand", "Greensand"),
        ("X (Y Remix)", "X (Y Mix)", "X (Y Remix)"),
    ] {
        let candidates = [track(1, 3, disc_one), track(2, 5, disc_two)];
        for number in [Some(3), None] {
            assert_eq!(
                None,
                claim_on(&candidates, number, file_title),
                "{file_title:?} numbered {number:?} reads alike disc 1 {disc_one:?} and disc 2 \
                     {disc_two:?}",
            );
        }
    }
}

#[test]
fn a_title_reading_alike_another_track_never_lands_by_its_length() {
    let slot = Track {
        duration_ms: Some(200_000),
        ..track(1, 3, "Greenland")
    };
    let candidates =
        CandidateTrack::prepare(vec![slot, track(1, 5, "Green Sand")], &BTreeSet::new());
    let tags = MusicTags {
        duration: Some(Duration::from_secs(200)),
        ..title_tags(Some(3), "Greensand")
    };
    assert_eq!(
        None,
        match_track_in_album(&candidates, 1, Some(3), &tags),
        "`Greensand` reads alike track 5, so its length does not place it at 3",
    );
}

#[test]
fn a_mix_descriptor_qualifier_is_no_named_remix() {
    for (file_title, slot_title, alike) in [
        ("X (Radio Remix)", "X (Radio Mix)", false),
        ("X (Club Remix)", "X (Club Mix)", false),
        ("X (Original Remix)", "X (Original Mix)", false),
        ("X (12\" Remix)", "X (12\" Mix)", false),
        ("X (2011 Remix)", "X (2011 Mix)", false),
        ("X (Kerri Chandler Remix)", "X (Kerri Chandler Mix)", true),
    ] {
        let slot = track(1, 2, slot_title);
        let candidates = [track(1, 1, "Opening"), slot.clone()];
        for number in [Some(2), None] {
            assert_eq!(
                alike.then(|| SlotMatch {
                    track: slot.clone(),
                    agreement: SlotAgreement::Decorated,
                    found_by: placed_by(number),
                }),
                claim_on(&candidates, number, file_title),
                "{file_title:?} numbered {number:?} {} {slot_title:?}",
                if alike {
                    "reads alike"
                } else {
                    "stays apart from"
                },
            );
        }
    }
}

#[test]
fn an_unvouched_file_naming_no_album_is_not_tagged_for_another() {
    let candidates = CandidateTrack::prepare(vec![track(1, 1, REMIX_SINGLE)], &BTreeSet::new());
    let untitled = MusicTags {
        track: Some(1),
        ..MusicTags::default()
    };
    assert_eq!(
        AlbumClaim::NoSlot,
        match_rescan_track(
            Path::new("/music/AllttA/Choo Choo/01.flac"),
            &untitled,
            AlbumIdentity::of(&remix_single(), &artist(None)),
            FileSite::AdoptedUnit,
            &candidates,
        ),
    );
}

#[test]
fn in_the_adopt_a_title_landing_on_a_track_outweighs_the_files_album_tags() {
    let slot = track(1, 1, "Choo Choo - Alligatorz Remix");
    let candidates = CandidateTrack::prepare(vec![slot.clone()], &BTreeSet::new());
    let mut remixer = artist(None);
    remixer.name = "Alligatorz".to_owned();
    for (case, site, tags, lands) in [
        (
            "the adopted unit",
            FileSite::AdoptedUnit,
            remix_tags(REMIX_SINGLE, None),
            true,
        ),
        (
            "an unvouched rescan",
            FileSite::Unvouched,
            remix_tags(REMIX_SINGLE, None),
            false,
        ),
        (
            "another album",
            FileSite::AdoptedUnit,
            remix_tags("Another Single", None),
            true,
        ),
        (
            "another release group",
            FileSite::AdoptedUnit,
            remix_tags(REMIX_SINGLE, Some(OTHER_RELEASE_GROUP)),
            true,
        ),
        (
            "another release group in a rescan",
            FileSite::Unvouched,
            remix_tags(REMIX_SINGLE, Some(OTHER_RELEASE_GROUP)),
            false,
        ),
    ] {
        assert_eq!(
            lands.then(|| SlotMatch::exact(slot.clone())),
            match_rescan_track(
                Path::new("/music/AllttA/Choo Choo/01 - Choo Choo.flac"),
                &tags,
                AlbumIdentity::of(&remix_single(), &remixer),
                site,
                &candidates,
            )
            .into_slot(),
            "{case}: the AllttA-tagged file lands on the Alligatorz single by its title only \
                 in the adopt",
        );
    }
}

#[test]
fn an_album_tag_without_the_folders_qualifier_names_the_adopted_album() {
    let remix = track(1, 23, "Sucre pimenté (Remix)");
    let candidates = CandidateTrack::prepare(
        vec![track(1, 22, "Banlieusard"), remix.clone()],
        &BTreeSet::new(),
    );
    let mut grodash = artist(None);
    grodash.name = "Grödash".to_owned();
    let tags = MusicTags {
        disc: Some(1),
        track: Some(23),
        title: Some(
            "Sucre pimenté (feat. Oxmo Puccino, Orelsan, Greg Frite, Busta Flex, Youssoupha, \
                 Dabaaz, 3010, 20Syl) (Remix)"
                .to_owned(),
        ),
        artist: Some("Grödash".to_owned()),
        album_title: Some("Crème 2 la crème".to_owned()),
        album_artist: Some("Grödash".to_owned()),
        ..MusicTags::default()
    };
    let landed = |site| {
        match_rescan_track(
            Path::new("/music/Grödash/Crème 2 la crème (Summertape)/Grödash - Sucre pimenté.mp3"),
            &tags,
            AlbumIdentity::of(&titled_album("Crème 2 la crème (Summertape)"), &grodash),
            site,
            &candidates,
        )
        .into_slot()
        .map(|slot| slot.track)
    };
    assert_eq!(
        (Some(remix), None),
        (landed(FileSite::AdoptedUnit), landed(FileSite::Unvouched)),
        "in the adopt the file tagged \"Crème 2 la crème\" lands at 23 of \"Crème 2 la crème \
             (Summertape)\"; a rescan still compares the album titles exactly",
    );
}

#[test]
fn an_untitled_file_names_the_adopted_album_only_by_an_agreeing_album_tag() {
    let slot = track(1, 1, "Devil");
    let candidates = CandidateTrack::prepare(vec![slot.clone()], &BTreeSet::new());
    let mut band = artist(None);
    band.name = "Electro Deluxe".to_owned();
    for (case, album_tag, album_title, lands) in [
        (
            "the album's version qualifier",
            "Home",
            "Home (Remixes)",
            false,
        ),
        (
            "the tag's version qualifier",
            "Home (Remixes)",
            "Home",
            false,
        ),
        (
            "the tag's edition qualifier",
            "Home (Deluxe Edition)",
            "Home",
            true,
        ),
        ("another album", "Away", "Home (Summertape)", false),
    ] {
        let tags = MusicTags {
            track: Some(1),
            album_title: Some(album_tag.to_owned()),
            album_artist: Some("Electro Deluxe".to_owned()),
            ..MusicTags::default()
        };
        let claim = match_rescan_track(
            Path::new("/music/Electro Deluxe/Home/01.flac"),
            &tags,
            AlbumIdentity::of(&titled_album(album_title), &band),
            FileSite::AdoptedUnit,
            &candidates,
        );
        assert_eq!(
            if lands {
                AlbumClaim::Slot(SlotMatch::exact(slot.clone()))
            } else {
                AlbumClaim::AnotherAlbum
            },
            claim,
            "{case}: a file tagged {album_tag:?} adopted as {album_title:?}",
        );
    }
}

const NINETEEN_NINETY_FIVE: [(&str, &str); 4] = [
    ("Johnson", "0e9249bd-3936-4152-9adc-8a9e5dcd41b6"),
    ("Love Hope Change", "9130a000-3784-4c20-8b25-39ee529d7fef"),
    ("Swallowed the Moon", "e6017099-bdfe-45ab-ad77-91a829b596fe"),
    ("Spring", "bce8d628-86b2-4624-93e5-66c025bddece"),
];

fn nineteen_ninety_five() -> Vec<Track> {
    (1_u16..)
        .zip(NINETEEN_NINETY_FIVE)
        .map(|(number, (title, recording))| Track {
            mb_id: Some(MbId::try_from(recording).expect("mbid")),
            ..track(1, number, title)
        })
        .collect()
}

fn carrying(recording: &str) -> MusicTags {
    MusicTags {
        recording_mbid: Some(MbId::try_from(recording).expect("mbid")),
        ..MusicTags::default()
    }
}

fn nineteen_ninety_five_claim(name: &str, tags: &MusicTags, site: FileSite) -> Option<Track> {
    let mut band = artist(None);
    band.name = "Kruder & Dorfmeister".to_owned();
    match_rescan_track(
        &Path::new("/music/Kruder & Dorfmeister/1995 (2020)").join(name),
        tags,
        AlbumIdentity::of(&titled_album("1995"), &band),
        site,
        &CandidateTrack::prepare(nineteen_ninety_five(), &BTreeSet::new()),
    )
    .into_slot()
    .map(|slot| {
        assert_eq!(
            SlotAgreement::Exact,
            slot.agreement,
            "{name} claims its slot exactly",
        );
        slot.track
    })
}

#[test]
fn in_the_adopt_an_untitled_file_is_named_by_the_title_its_name_gives_its_number() {
    let tracks = nineteen_ninety_five();
    let love_hope_change = "Kruder & Dorfmeister - 1995 - 02 - Love Hope Change.flac";
    for (case, name, tags, site, lands) in [
        (
            "its own number and title",
            love_hope_change,
            carrying(NINETEEN_NINETY_FIVE[1].1),
            FileSite::AdoptedUnit,
            Some(&tracks[1]),
        ),
        (
            "no recording id",
            "04 - Spring.flac",
            MusicTags::default(),
            FileSite::AdoptedUnit,
            Some(&tracks[3]),
        ),
        (
            "a rescan of the album's folder",
            love_hope_change,
            carrying(NINETEEN_NINETY_FIVE[1].1),
            FileSite::OwnedFolder,
            None,
        ),
        (
            "an unvouched rescan",
            love_hope_change,
            carrying(NINETEEN_NINETY_FIVE[1].1),
            FileSite::Unvouched,
            None,
        ),
    ] {
        assert_eq!(
            lands.cloned(),
            nineteen_ninety_five_claim(name, &tags, site),
            "{case}: {name} lands on {lands:?}",
        );
    }
}

#[test]
fn an_untitled_file_whose_name_or_tags_disagree_with_its_slot_is_not_named_by_its_name() {
    for (case, name, tags) in [
        (
            "another track's title at its number",
            "Kruder & Dorfmeister - 1995 - 03 - Johnson.flac",
            MusicTags::default(),
        ),
        (
            "a number the album lacks",
            "Kruder & Dorfmeister - 1995 - 05 - Johnson.flac",
            MusicTags::default(),
        ),
        (
            "a title agreeing only once decorated",
            "04 - Spring (2020 Remaster).flac",
            MusicTags::default(),
        ),
        (
            "a recording id naming another track",
            "Kruder & Dorfmeister - 1995 - 02 - Love Hope Change.flac",
            carrying(NINETEEN_NINETY_FIVE[0].1),
        ),
        (
            "a number tag other than the name's",
            "02 - Love Hope Change.flac",
            MusicTags {
                track: Some(3),
                ..MusicTags::default()
            },
        ),
    ] {
        assert_eq!(
            None,
            nineteen_ninety_five_claim(name, &tags, FileSite::AdoptedUnit),
            "{case}: {name} is not named by its name",
        );
    }
}

#[test]
fn a_file_name_title_naming_two_tracks_places_nothing() {
    let candidates =
        CandidateTrack::prepare(album_of(&["Intro", "Bumps", "Intro"]), &BTreeSet::new());
    let mut band = artist(None);
    band.name = "The Deli".to_owned();
    assert_eq!(
        AlbumClaim::NoSlot,
        match_rescan_track(
            Path::new("/music/The Deli/Bumps Tape (2016)/01 - Intro.wav"),
            &MusicTags::default(),
            AlbumIdentity::of(&titled_album("Bumps Tape"), &band),
            FileSite::AdoptedUnit,
            &candidates,
        ),
        "a name whose title reads alike two tracks places nothing",
    );
}

fn titled_album(title: &str) -> Album {
    Album {
        title: title.to_owned(),
        release_type: ReleaseType::Album,
        ..remix_single()
    }
}

fn album_of(titles: &[&str]) -> Vec<Track> {
    (1_u16..)
        .zip(titles)
        .map(|(number, title)| track(1, number, title))
        .collect()
}

fn numbered(candidates: &[Track], number: u16, file_title: &str) -> Option<Track> {
    match_track_in_album(
        &CandidateTrack::prepare(candidates.to_vec(), &BTreeSet::new()),
        1,
        Some(number),
        &title_tags(Some(number), file_title),
    )
    .map(|slot| slot.track)
}

fn remix_tags(album: &str, release_group: Option<&str>) -> MusicTags {
    MusicTags {
        track: Some(1),
        title: Some("Choo Choo (Alligatorz Remix)".to_owned()),
        artist: Some("AllttA".to_owned()),
        album_title: Some(album.to_owned()),
        album_release_group_mbid: release_group
            .map(|raw| MbId::try_from(raw).expect("the release-group id is a valid mbid")),
        ..MusicTags::default()
    }
}

fn remix_single() -> Album {
    Album {
        id: 1,
        artist_id: 1,
        mb_id: None,
        title: REMIX_SINGLE.to_owned(),
        release_type: ReleaseType::Single,
        released_at: None,
        monitored: false,
        cover_art_url: None,
    }
}

fn claim_on(candidates: &[Track], number: Option<u16>, file_title: &str) -> Option<SlotMatch> {
    match_track_in_album(
        &CandidateTrack::prepare(candidates.to_vec(), &BTreeSet::new()),
        1,
        number,
        &title_tags(number, file_title),
    )
}

fn placed_by(number: Option<u16>) -> FoundBy {
    if number.is_some() {
        FoundBy::Number
    } else {
        FoundBy::Title
    }
}

fn by_title_alone(candidates: &[Track], file_title: &str) -> Option<Track> {
    match_track_in_album(
        &CandidateTrack::prepare(candidates.to_vec(), &BTreeSet::new()),
        1,
        None,
        &title_tags(None, file_title),
    )
    .map(|slot| slot.track)
}

#[test]
fn an_outcome_names_the_album_it_landed_a_file_on() {
    let landed = || LandedTrack {
        track_id: 3,
        disc: 1,
        track: 6,
        title: "T".to_owned(),
        artist: None,
        path: "/x.flac".to_owned(),
        source: "/x.flac".to_owned(),
        size_bytes: 1,
        quality: None,
    };
    let source = || "/y.flac".to_owned();
    let outcomes = [
        MusicImportOutcome::Imported {
            album_id: 7,
            landed: landed(),
        },
        MusicImportOutcome::Replaced {
            album_id: 8,
            landed: landed(),
            replaced: source(),
        },
        MusicImportOutcome::SkippedIdentical {
            album_id: 9,
            landed: landed(),
        },
        MusicImportOutcome::Conflict {
            album_id: 9,
            source: source(),
            destination: source(),
        },
        MusicImportOutcome::NoTrackMatch { source: source() },
        MusicImportOutcome::ContestedSlot {
            album_id: 9,
            track_id: 3,
            source: source(),
            duration_ms: None,
            held: true,
        },
        MusicImportOutcome::RemovedAsCopy {
            album_id: 9,
            track_id: 3,
            source: source(),
            kept: source(),
        },
        MusicImportOutcome::RecordedOnAnotherAlbum {
            album_id: 9,
            source: source(),
        },
        MusicImportOutcome::TaggedForAnotherAlbum {
            album_id: 9,
            source: source(),
        },
        MusicImportOutcome::SkippedNonUtf8Path { path: source() },
    ];
    assert_eq!(
        vec![
            Some(7),
            Some(8),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None
        ],
        outcomes
            .iter()
            .map(MusicImportOutcome::landed_album_id)
            .collect::<Vec<_>>(),
        "an imported file or a better copy names its album; every other outcome none",
    );
}
