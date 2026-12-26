//! What the log says of an album the tidy-up of the music folders leaves as it
//! is.

use cider_core::Album;
use cider_import::music::tidy::{Names, StayReason, Staying};

use crate::acquire::shared;

/// Name `album`, the folder it stays in and why, once at INFO.
pub fn log(album: &Album, staying: &Staying) {
    tracing::info!(
        album_id = album.id,
        album = %shared::sanitize_release_title(&album.title),
        folder = %shared::sanitize_release_title(&staying.folder.to_string_lossy()),
        reason = %shared::sanitize_release_title(&words(&staying.reason)),
        "[tidy-up] an album stays as it is",
    );
}

fn words(reason: &StayReason) -> String {
    match reason {
        StayReason::UnknownSongs(names) => {
            format!("cider does not know {}", all_of(names))
        }
        StayReason::UnknownArtists(names) => {
            format!(
                "MusicBrainz's artists are not known yet for {}",
                all_of(names)
            )
        }
        StayReason::OtherTitles(names) => format!(
            "the title of another song of the album is carried by {}",
            all_of(names)
        ),
        StayReason::NameWantedTwice(name) => format!("two of its songs would be named {name}"),
        StayReason::NameHeld(name) => format!("another file has the name {name}"),
        StayReason::NameTooLong(name) => format!("the new name {name} is too long"),
        StayReason::SongMissing(name) => format!("{name} is not on the disk"),
        StayReason::NoPlainFile(name) => format!("{name} is a link or no plain file"),
        StayReason::OutsideLibrary(path) => format!("{path} lies in no library folder"),
        StayReason::OtherLibraryFolder(path) => {
            format!("{path} lies in another library folder than its artist")
        }
        StayReason::LinkRefused(name) => {
            format!("the disk refused to give the name {name} or to keep it")
        }
        StayReason::Unreadable => "its files cannot be read".to_owned(),
        StayReason::Changed => "it changed while cider was moving it".to_owned(),
    }
}

fn all_of(Names { first, more }: &Names) -> String {
    match more {
        0 => first.clone(),
        1 => format!("{first} and 1 more song"),
        more => format!("{first} and {more} more songs"),
    }
}

#[cfg(test)]
mod test {
    use cider_import::music::tidy::{Names, StayReason};

    use super::words;

    #[test]
    fn each_reason_says_what_holds_the_album_and_names_it() {
        let names = |more| Names {
            first: "02 Swamp Rat.mp3".to_owned(),
            more,
        };
        let name = || "01 - Odessa.flac".to_owned();

        assert_eq!(
            [
                "cider does not know 02 Swamp Rat.mp3",
                "MusicBrainz's artists are not known yet for 02 Swamp Rat.mp3 and 1 more song",
                "the title of another song of the album is carried by 02 Swamp Rat.mp3 and 2 more songs",
                "two of its songs would be named 01 - Odessa.flac",
                "another file has the name 01 - Odessa.flac",
                "the new name 01 - Odessa.flac is too long",
                "01 - Odessa.flac is not on the disk",
                "01 - Odessa.flac is a link or no plain file",
                "01 - Odessa.flac lies in no library folder",
                "01 - Odessa.flac lies in another library folder than its artist",
                "the disk refused to give the name 01 - Odessa.flac or to keep it",
                "its files cannot be read",
                "it changed while cider was moving it",
            ]
            .map(str::to_owned),
            [
                StayReason::UnknownSongs(names(0)),
                StayReason::UnknownArtists(names(1)),
                StayReason::OtherTitles(names(2)),
                StayReason::NameWantedTwice(name()),
                StayReason::NameHeld(name()),
                StayReason::NameTooLong(name()),
                StayReason::SongMissing(name()),
                StayReason::NoPlainFile(name()),
                StayReason::OutsideLibrary(name()),
                StayReason::OtherLibraryFolder(name()),
                StayReason::LinkRefused(name()),
                StayReason::Unreadable,
                StayReason::Changed,
            ]
            .map(|reason| words(&reason)),
        );
    }
}
