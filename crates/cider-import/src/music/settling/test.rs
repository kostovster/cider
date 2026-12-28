use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use cider_core::{Album, Artist, MbId, ReleaseType, Track};
use cider_storage::test_util::at;

use crate::music::matching::OwnTitle;
use crate::music::parse::MusicTags;
use crate::music::tags::SongTags;

use super::{Naming, TitlePlacement};

const RECORDING: &str = "0f6a5e3c-1d2b-4c5d-8e9f-0a1b2c3d4e5f";
const LENGTH: Duration = Duration::from_secs(200);

#[test]
fn a_song_takes_what_its_own_title_and_length_bear_out() {
    let of_track = |title: Option<&str>, length| {
        song_tags(&MusicTags {
            title: title.map(str::to_owned),
            duration: length,
            ..MusicTags::default()
        })
        .map(|song| (song.title.is_some(), song.recording.is_some(), song.track))
    };
    let near = Some(LENGTH + Duration::from_secs(2));
    let far = Some(LENGTH + Duration::from_secs(3));

    assert_eq!(
        [
            Some((true, true, 1)),
            Some((true, false, 1)),
            Some((true, false, 1)),
            Some((false, false, 1)),
            Some((false, false, 1)),
            Some((false, false, 1)),
            Some((false, false, 1)),
            None,
        ],
        [
            of_track(Some("Living the dream"), near),
            of_track(Some("Living The Dream"), far),
            of_track(Some("Living The Dream"), None),
            of_track(Some(" "), near),
            of_track(None, near),
            of_track(Some("Living The Dream (Instrumental)"), near),
            of_track(Some("Something Else"), near),
            of_track(Some("Second Song"), near),
        ],
        "(title, recording id, number): the title when the song's own says the same, the \
         recording id when it is as long too, and nothing of the track for a song that names \
         another",
    );
}

#[test]
fn a_guest_only_the_song_s_own_title_names_keeps_that_title() {
    let taken = |own: &str, of_track: &str| {
        let tags = MusicTags {
            title: Some(own.to_owned()),
            duration: Some(LENGTH),
            ..MusicTags::default()
        };
        song_tags_on(&track(1, of_track), &tags)
            .map(|song| (song.title, song.recording.is_some(), song.track))
    };
    let credited = "The Pit (feat. Method Man)";

    assert_eq!(
        [
            Some((None, true, 1)),
            Some((None, true, 1)),
            Some((Some(credited.to_owned()), true, 1)),
            Some((Some(credited.to_owned()), true, 1)),
            Some((Some("The Pit".to_owned()), true, 1)),
        ],
        [
            taken(credited, "The Pit"),
            taken("The Pit feat. Method Man", "The Pit"),
            taken("The Pit featuring Method Man", credited),
            taken("the pit", credited),
            taken("the pit", "The Pit"),
        ],
        "(title, recording id, number): it is this song all the same",
    );
}

#[test]
fn a_title_without_a_latin_letter_is_judged_letter_for_letter() {
    let (own, other) = (track(1, "劣等歌"), track(2, "カガミ"));
    let placeholder = track(3, "[untitled]");
    let tracks = [own.clone(), other, placeholder];
    let says = |title: &str| {
        let tags = MusicTags {
            title: Some(title.to_owned()),
            ..MusicTags::default()
        };
        OwnTitle::of(&tags, &own, &tracks)
    };

    assert_eq!(
        [
            OwnTitle::ThisSong,
            OwnTitle::AnotherSong,
            OwnTitle::Unlike,
            OwnTitle::Unlike,
        ],
        ["劣等歌 ", "カガミ", "君だけに愛を", "[untitled]"].map(says),
    );
}

#[test]
fn a_file_judged_to_be_the_track_takes_all_of_its_names() {
    let track = track(1, "Living The Dream");
    let (album, artist) = (album(), artist());

    let tags = placement(&album, &artist)
        .tags(&Naming::of_the_track(Path::new("01.flac"), &track, None))
        .song;

    assert_eq!(
        Some(SongTags {
            title: Some("Living The Dream".to_owned()),
            disc: 1,
            disc_total: 1,
            track: 1,
            track_total: 2,
            recording: Some(mbid()),
        }),
        tags,
    );
}

fn song_tags(tags: &MusicTags) -> Option<SongTags> {
    song_tags_on(&track(1, "Living The Dream"), tags)
}

fn song_tags_on(track: &Track, tags: &MusicTags) -> Option<SongTags> {
    let (album, artist) = (album(), artist());
    placement(&album, &artist)
        .tags(&Naming::new(Path::new("01.flac"), track, tags))
        .song
}

fn placement<'unit>(album: &'unit Album, artist: &'unit Artist) -> TitlePlacement<'unit> {
    TitlePlacement {
        album,
        artist,
        tracks: vec![track(1, "Living The Dream"), track(2, "Second Song")],
        credits: HashMap::new(),
        release: None,
    }
}

fn track(number: u16, title: &str) -> Track {
    Track {
        id: number.into(),
        album_id: 1,
        mb_id: Some(mbid()),
        disc_number: 1,
        track_number: number,
        title: title.to_owned(),
        duration_ms: i64::try_from(LENGTH.as_millis()).ok(),
    }
}

fn album() -> Album {
    Album {
        id: 1,
        artist_id: 1,
        mb_id: None,
        title: "Living The Dream".to_owned(),
        release_type: ReleaseType::Album,
        released_at: None,
        monitored: true,
        cover_art_url: None,
    }
}

fn artist() -> Artist {
    Artist {
        id: 1,
        mb_id: None,
        name: "Radiohead".to_owned(),
        sort_name: "Radiohead".to_owned(),
        country: None,
        genres: Vec::new(),
        monitored: true,
        metadata_profile_id: 1,
        quality_profile_id: 1,
        root_folder_id: 1,
        path: None,
        added_at: at(1),
        last_search_at: None,
        image_url: None,
        bio: None,
        bio_source_url: None,
    }
}

fn mbid() -> MbId {
    MbId::try_from(RECORDING).expect("an mbid")
}
