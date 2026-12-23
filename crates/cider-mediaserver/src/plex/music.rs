use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

use cider_core::{MediaType, SearchName};

use crate::{PlexClient, PlexError};

use super::albums::{EntryRow, HeldAlbum, MusicEntry, TrackRow};
use super::link::{self, PlexLookup};

// One request each, from the bucket the library refreshes and the cleanup share.
const MAX_ENTRIES_READ: usize = 30;

const VARIOUS_ARTISTS: &str = "Various Artists";

// Typographic marks, and how a tag typed on a keyboard writes them.
const PLAIN_MARKS: [(char, &str); 11] = [
    ('\u{2018}', "'"),
    ('\u{2019}', "'"),
    ('\u{2032}', "'"),
    ('\u{201C}', "\""),
    ('\u{201D}', "\""),
    ('\u{2010}', "-"),
    ('\u{2011}', "-"),
    ('\u{2013}', "-"),
    ('\u{2014}', "-"),
    ('\u{2026}', "..."),
    ('\u{00D7}', "x"),
];

/// An artist cider holds albums of, and the ones to look for him by.
#[derive(Debug)]
pub struct HeldArtist {
    name: String,
    albums: Vec<HeldAlbum>,
}

impl HeldArtist {
    /// The artist called `name`, looked for by `albums` in their order where
    /// his name does not settle it; one with no file is left out.
    #[must_use]
    pub fn new(name: String, albums: Vec<HeldAlbum>) -> Self {
        let albums = albums
            .into_iter()
            .filter(|album| 0 < album.file_count())
            .collect();
        Self { name, albums }
    }

    // `named` are the entries of his name; one of them settles it without an album.
    fn is_parent_of(&self, album: &EntryRow, named: &[String]) -> bool {
        if named.is_empty() {
            album.parent_title.as_deref().is_some_and(|parent| {
                !same_name(parent, VARIOUS_ARTISTS) || same_name(&self.name, VARIOUS_ARTISTS)
            })
        } else {
            album
                .parent_rating_key
                .as_ref()
                .is_some_and(|parent| named.contains(parent))
        }
    }
}

struct Candidate {
    held: usize,
    place: usize,
    entry: EntryRow,
}

impl Candidate {
    const fn rank(&self) -> (usize, Reverse<usize>) {
        (self.held, Reverse(self.place))
    }
}

struct EntryChoice<'album> {
    album: &'album HeldAlbum,
    locations: &'album [PathBuf],
    seen: HashSet<&'album Path>,
    best: Option<Candidate>,
}

impl<'album> EntryChoice<'album> {
    fn new(album: &'album HeldAlbum, locations: &'album [PathBuf]) -> Self {
        Self {
            album,
            locations,
            seen: HashSet::new(),
            best: None,
        }
    }

    // `place` is where Plex lists `entry` among all it answered.
    fn weigh(&mut self, place: usize, entry: EntryRow, tracks: &[TrackRow]) {
        let files: HashSet<&Path> = tracks
            .iter()
            .flat_map(TrackRow::files)
            .flatten()
            .filter_map(|file| self.album.file_at(file, self.locations))
            .collect();
        let candidate = Candidate {
            held: files.len(),
            place,
            entry,
        };
        self.seen.extend(files);
        if 0 < candidate.held
            && self
                .best
                .as_ref()
                .is_none_or(|best| best.rank() < candidate.rank())
        {
            self.best = Some(candidate);
        }
    }

    // Plex files a track under one entry, so another holds at most the files not seen yet.
    fn is_settled(&self) -> bool {
        self.best
            .as_ref()
            .is_some_and(|best| self.album.file_count() - self.seen.len() < best.held)
    }
}

impl PlexClient {
    /// The entry holding the most of `album`'s files, at least one of them,
    /// among those of its title and the first others whose title contains it,
    /// 30 in all.
    ///
    /// # Errors
    /// [`PlexError`] as Plex failed a request of the lookup;
    /// [`PlexError::Unreachable`] also for an id of the server or an entry no
    /// address can carry, and past the lookup's deadline.
    pub async fn find_album(&self, album: &HeldAlbum) -> Result<PlexLookup, PlexError> {
        self.lookup(MediaType::Music, |section| self.album_key(section, album))
            .await
    }

    /// The one entry of `artist`'s name; with none or several, the artist of
    /// the entry of one of his albums, of his name where there are several,
    /// and never Various Artists for anyone else.
    ///
    /// # Errors
    /// [`PlexError`] as Plex failed a request of the lookup;
    /// [`PlexError::Unreachable`] also for an id of the server or an entry no
    /// address can carry, and past the lookup's deadline.
    pub async fn find_artist(&self, artist: &HeldArtist) -> Result<PlexLookup, PlexError> {
        self.lookup(MediaType::Music, |section| self.artist_key(section, artist))
            .await
    }

    async fn album_key(
        &self,
        section: &str,
        album: &HeldAlbum,
    ) -> Result<Option<String>, PlexError> {
        if album.file_count() == 0 {
            return Ok(None);
        }
        let locations = self.section_locations(section).await?;
        self.album_entry(section, &locations, album)
            .await?
            .map(|entry| link::item_key(entry.rating_key))
            .transpose()
    }

    async fn album_entry(
        &self,
        section: &str,
        locations: &[PathBuf],
        album: &HeldAlbum,
    ) -> Result<Option<EntryRow>, PlexError> {
        let mut choice = EntryChoice::new(album, locations);
        let mut read = HashSet::new();
        let mut answered = 0;
        for title in spellings(album.title()) {
            let mut entries: Vec<(usize, EntryRow)> = self
                .search_music(section, MusicEntry::Album, &title)
                .await?
                .into_iter()
                .enumerate()
                .map(|(place, entry)| (answered + place, entry))
                .collect();
            answered += entries.len();
            // The entries of the very title are read first: a title of two letters stands in
            // hundreds of others.
            entries.sort_by_key(|(_, entry)| {
                !entry
                    .title
                    .as_deref()
                    .is_some_and(|own| same_name(own, album.title()))
            });
            for (place, entry) in entries {
                if choice.is_settled() || read.len() == MAX_ENTRIES_READ {
                    break;
                }
                let key = link::item_key(entry.rating_key.clone())?;
                if read.insert(key.clone()) {
                    choice.weigh(place, entry, &self.entry_tracks(&key).await?);
                }
            }
            if choice.is_settled() {
                break;
            }
        }
        Ok(choice.best.map(|best| best.entry))
    }

    async fn artist_key(
        &self,
        section: &str,
        artist: &HeldArtist,
    ) -> Result<Option<String>, PlexError> {
        let mut named = self.artists_named(section, &artist.name).await?;
        if named.len() == 1 {
            return Ok(named.pop());
        }
        if artist.albums.is_empty() {
            return Ok(None);
        }
        let locations = self.section_locations(section).await?;
        for album in &artist.albums {
            let entry = self.album_entry(section, &locations, album).await?;
            if let Some(entry) = entry.filter(|entry| artist.is_parent_of(entry, &named)) {
                return link::item_key(entry.parent_rating_key).map(Some);
            }
        }
        Ok(None)
    }

    async fn artists_named(&self, section: &str, name: &str) -> Result<Vec<String>, PlexError> {
        let mut named = Vec::new();
        for spelling in spellings(name) {
            let entries = self
                .search_music(section, MusicEntry::Artist, &spelling)
                .await?;
            for entry in entries {
                if entry.title.is_some_and(|own| same_name(&own, name)) {
                    let key = link::item_key(entry.rating_key)?;
                    if !named.contains(&key) {
                        named.push(key);
                    }
                }
            }
        }
        Ok(named)
    }
}

fn same_name(one: &str, other: &str) -> bool {
    SearchName::new(one).folded_title() == SearchName::new(other).folded_title()
}

fn spellings(title: &str) -> Vec<Cow<'_, str>> {
    let plain = PLAIN_MARKS
        .iter()
        .fold(title.to_owned(), |plain, &(mark, typed)| {
            plain.replace(mark, typed)
        });
    if plain == title {
        vec![Cow::Borrowed(title)]
    } else {
        vec![Cow::Borrowed(title), Cow::Owned(plain)]
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::path::PathBuf;

    use serde_json::{Value, json};
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer};

    use crate::{HeldAlbum, PlexError, PlexSections};

    use super::super::mock;
    use super::{EntryChoice, EntryRow, HeldArtist, PlexLookup, TrackRow};

    const ALBUM_SEARCH: &str = include_str!("../../tests/fixtures/plex/album-search.json");
    const ARTIST_SEARCH: &str = include_str!("../../tests/fixtures/plex/artist-search.json");

    const ALBUMS: &str = "9";
    const ARTISTS: &str = "8";

    #[tokio::test]
    async fn an_album_is_the_entry_whose_tracks_are_its_files() {
        let server = mock::plex().await;
        found_by(&server, ALBUMS, "Animals", ALBUM_SEARCH).await;
        tracks(&server, "401", &["Pink Floyd/Animals/01 Dogs.flac"]).await;

        let found = mock::client(&server).find_album(&animals()).await;

        assert_eq!(mock::listed("401"), found.expect("the lookup ends"));
        assert_eq!(
            vec![
                "/library/sections",
                "/library/sections/7/search?title=Animals&type=9",
                "/library/metadata/401/children",
                "/identity",
            ],
            mock::asked(&server).await,
        );
    }

    #[tokio::test]
    async fn an_album_is_the_entry_holding_the_most_of_its_files_whoever_plex_files_it_under() {
        let server = mock::plex().await;
        let entries = [
            entry("501", "Animals", "Pink Floyd"),
            entry("502", "Animals (Remastered)", "Pink Floyd + Roger Waters"),
            entry("503", "Animals", "Someone Else"),
        ];
        found_by(&server, ALBUMS, "Animals", &container(&entries)).await;
        tracks(&server, "501", &["Pink Floyd/Animals/01 Dogs.flac"]).await;
        tracks(
            &server,
            "502",
            &[
                "Pink Floyd/Animals/02 Pigs.flac",
                "Pink Floyd/Animals/03 Sheep.flac",
                "Pink Floyd/Animals (Remastered)/04 Bonus.flac",
            ],
        )
        .await;
        tracks(&server, "503", &["Someone Else/Animals/01 Cat.flac"]).await;

        let found = mock::client(&server).find_album(&animals()).await;

        assert_eq!(mock::listed("502"), found.expect("the lookup ends"));
    }

    #[tokio::test]
    async fn an_entry_of_the_title_holding_no_file_of_the_album_is_not_it() {
        let server = mock::plex().await;
        let entries = [entry("503", "Animals", "Pink Floyd")];
        found_by(&server, ALBUMS, "Animals", &container(&entries)).await;
        tracks(&server, "503", &["Someone Else/Animals/01 Dogs.flac"]).await;

        let found = mock::client(&server).find_album(&animals()).await;

        assert_eq!(PlexLookup::NotListed, found.expect("the lookup ends"));
    }

    #[tokio::test]
    async fn entries_holding_as_many_of_the_files_go_to_the_one_plex_lists_first() {
        let server = mock::plex().await;
        let entries = [
            entry("501", "Animals (Live)", "Pink Floyd"),
            entry("502", "Animals", "Pink Floyd"),
        ];
        found_by(&server, ALBUMS, "Animals", &container(&entries)).await;
        tracks(&server, "501", &["Pink Floyd/Animals/01 Dogs.flac"]).await;
        tracks(&server, "502", &["Pink Floyd/Animals/02 Pigs.flac"]).await;

        let found = mock::client(&server).find_album(&animals()).await;

        assert_eq!(mock::listed("501"), found.expect("the lookup ends"));
    }

    // One title in a library of thousands stands in hundreds of others.
    #[tokio::test]
    async fn a_short_title_reads_no_entry_that_cannot_hold_more() {
        let server = mock::plex().await;
        let mut entries: Vec<_> = (0..60)
            .map(|number| entry(&format!("6{number:02}"), "Audio", "Many"))
            .collect();
        entries.push(entry("700", "IO", "Pink Floyd"));
        found_by(&server, ALBUMS, "IO", &container(&entries)).await;
        tracks(&server, "700", &["Pink Floyd/IO/01 In.flac"]).await;

        let found = mock::client(&server)
            .find_album(&album("IO", &["Pink Floyd/IO/01 In.flac"]))
            .await;

        assert_eq!(mock::listed("700"), found.expect("the lookup ends"));
        assert_eq!(
            4,
            mock::asked(&server).await.len(),
            "the entry of the very title is read first, and it holds every file",
        );
    }

    #[tokio::test]
    async fn a_short_title_plex_does_not_list_costs_a_bounded_number_of_requests() {
        let server = mock::plex().await;
        let entries: Vec<_> = (600..660)
            .map(|key| entry(&key.to_string(), "Audio", "Many"))
            .collect();
        found_by(&server, ALBUMS, "IO", &container(&entries)).await;
        for key in 600..660 {
            tracks(&server, &key.to_string(), &["Many/Audio/01 One.flac"]).await;
        }

        let found = mock::client(&server)
            .find_album(&album("IO", &["Pink Floyd/IO/01 In.flac"]))
            .await;

        assert_eq!(PlexLookup::NotListed, found.expect("the lookup ends"));
        assert_eq!(
            32,
            mock::asked(&server).await.len(),
            "the folders, the search and the first 30 entries",
        );
    }

    // Every way of filing four tracks under three entries or none, read in both directions.
    #[test]
    fn a_settled_choice_is_the_one_reading_on_would_make() {
        const FILES: [&str; 4] = ["1", "2", "3", "4"];
        const ENTRIES: usize = 3;
        let held = album("Animals", &FILES);
        let locations = [PathBuf::from("/Music")];
        for filing in 0..(ENTRIES + 1).pow(4) {
            let under =
                |file: usize| filing / (ENTRIES + 1).pow([0, 1, 2, 3][file]) % (ENTRIES + 1);
            let tracks: Vec<Vec<TrackRow>> = (0..ENTRIES)
                .map(|place| {
                    let files: Vec<_> = (0..FILES.len())
                        .filter(|&file| under(file) == place)
                        .map(|file| playing(FILES[file]))
                        .collect();
                    serde_json::from_value(Value::Array(files)).expect("track rows")
                })
                .collect();
            let most = tracks.iter().map(Vec::len).max().unwrap_or_default();
            let expected = tracks
                .iter()
                .position(|files| 0 < most && files.len() == most);
            for order in [[0, 1, 2], [2, 1, 0]] {
                let mut choice = EntryChoice::new(&held, &locations);
                for place in order {
                    if !choice.is_settled() {
                        choice.weigh(place, unnamed(), &tracks[place]);
                    }
                }
                assert_eq!(
                    expected,
                    choice.best.map(|best| best.place),
                    "filing {filing}, read {order:?}",
                );
            }
        }
    }

    #[tokio::test]
    async fn an_album_plex_spells_with_plain_marks_is_found_by_them() {
        let server = mock::plex().await;
        found_by(&server, ALBUMS, "Rock ’n’ Roll – Live…", &container(&[])).await;
        let entries = [entry("801", "Rock 'n' Roll - Live...", "Led Zeppelin")];
        found_by(
            &server,
            ALBUMS,
            "Rock 'n' Roll - Live...",
            &container(&entries),
        )
        .await;
        tracks(&server, "801", &["Led Zeppelin/Live/01 Intro.flac"]).await;

        let found = mock::client(&server)
            .find_album(&album(
                "Rock ’n’ Roll – Live…",
                &["Led Zeppelin/Live/01 Intro.flac"],
            ))
            .await;

        assert_eq!(mock::listed("801"), found.expect("the lookup ends"));
    }

    #[tokio::test]
    async fn an_album_with_no_file_under_a_root_folder_asks_plex_nothing() {
        let server = mock::plex().await;

        let found = mock::client(&server)
            .find_album(&album("Animals", &[]))
            .await;

        assert_eq!(PlexLookup::NotListed, found.expect("the lookup ends"));
        assert_eq!(Vec::<String>::new(), mock::asked(&server).await);
    }

    #[tokio::test]
    async fn an_artist_is_the_one_entry_of_his_name() {
        let server = mock::plex().await;
        found_by(&server, ARTISTS, "Pink Floyd", ARTIST_SEARCH).await;

        let found = mock::client(&server)
            .find_artist(&artist("Pink Floyd", vec![animals()]))
            .await;

        assert_eq!(mock::listed("301"), found.expect("the lookup ends"));
        assert_eq!(
            vec![
                "/library/sections/7/search?title=Pink Floyd&type=8",
                "/identity",
            ],
            mock::asked(&server).await,
            "one entry of his name settles it, so none of his albums is looked for",
        );
    }

    #[tokio::test]
    async fn an_artist_s_name_is_compared_as_names_are() {
        let server = mock::plex().await;
        found_by(&server, ARTISTS, "Guns N’ Roses", &container(&[])).await;
        let entries = [
            entry("311", "GUNS N' ROSES", ""),
            entry("312", "Guns N' Roses Tribute", ""),
        ];
        found_by(&server, ARTISTS, "Guns N' Roses", &container(&entries)).await;

        let found = mock::client(&server)
            .find_artist(&artist("Guns N’ Roses", Vec::new()))
            .await;

        assert_eq!(mock::listed("311"), found.expect("the lookup ends"));
    }

    #[tokio::test]
    async fn an_artist_plex_lists_twice_is_the_one_holding_his_album() {
        let server = mock::plex().await;
        let twice = [
            entry("301", "Pink Floyd", ""),
            entry("309", "Pink Floyd", ""),
        ];
        found_by(&server, ARTISTS, "Pink Floyd", &container(&twice)).await;
        let filed_together = [json!({
            "ratingKey": "411", "title": "Pulse",
            "parentRatingKey": "333", "parentTitle": "Pink Floyd & Friends",
        })];
        found_by(&server, ALBUMS, "Pulse", &container(&filed_together)).await;
        tracks(&server, "411", &["Pink Floyd/Pulse/01 Shine On.flac"]).await;
        let own = [json!({
            "ratingKey": "401", "title": "Animals",
            "parentRatingKey": "309", "parentTitle": "Pink Floyd",
        })];
        found_by(&server, ALBUMS, "Animals", &container(&own)).await;
        tracks(&server, "401", &["Pink Floyd/Animals/01 Dogs.flac"]).await;
        let pulse = album("Pulse", &["Pink Floyd/Pulse/01 Shine On.flac"]);

        let found = mock::client(&server)
            .find_artist(&artist("Pink Floyd", vec![pulse, animals()]))
            .await;

        assert_eq!(
            mock::listed("309"),
            found.expect("the lookup ends"),
            "an entry of another name is passed over for the next album",
        );
    }

    #[tokio::test]
    async fn an_artist_plex_calls_otherwise_is_the_one_its_album_is_filed_under() {
        let server = mock::plex().await;
        found_by(&server, ARTISTS, "Burial", &container(&[])).await;
        let entries = [json!({
            "ratingKey": "421", "title": "Untrue",
            "parentRatingKey": "321", "parentTitle": "Burial + Four Tet + Thom Yorke",
        })];
        found_by(&server, ALBUMS, "Untrue", &container(&entries)).await;
        tracks(&server, "421", &["Burial/Untrue/02 Archangel.flac"]).await;
        let untrue = album("Untrue", &["Burial/Untrue/02 Archangel.flac"]);

        let found = mock::client(&server)
            .find_artist(&artist("Burial", vec![untrue]))
            .await;

        assert_eq!(mock::listed("321"), found.expect("the lookup ends"));
    }

    #[tokio::test]
    async fn various_artists_stands_for_nobody_else() {
        let compilation = "Various Artists";
        for (name, found_as) in [
            ("Danny Breaks", PlexLookup::NotListed),
            (compilation, mock::listed("399")),
        ] {
            let server = mock::plex().await;
            found_by(&server, ARTISTS, name, &container(&[])).await;
            let entries = [json!({
                "ratingKey": "431", "title": "Dope",
                "parentRatingKey": "399", "parentTitle": compilation,
            })];
            found_by(&server, ALBUMS, "Dope", &container(&entries)).await;
            tracks(&server, "431", &["Dope/01 One.flac"]).await;

            let found = mock::client(&server)
                .find_artist(&artist(name, vec![album("Dope", &["Dope/01 One.flac"])]))
                .await;

            assert_eq!(found_as, found.expect("the lookup ends"), "{name}");
        }
    }

    #[tokio::test]
    async fn music_with_no_library_asks_plex_nothing() {
        let server = mock::plex().await;
        let plex = mock::client_over(&server, PlexSections::default());

        let found = [
            plex.find_album(&animals()).await,
            plex.find_artist(&artist("Pink Floyd", vec![animals()]))
                .await,
        ];

        for lookup in found {
            assert_eq!(PlexLookup::NoLibrary, lookup.expect("nothing can fail"));
        }
        assert_eq!(Vec::<String>::new(), mock::asked(&server).await);
    }

    #[tokio::test]
    async fn an_entry_keyed_by_no_number_is_a_failure_and_no_link() {
        let server = mock::plex().await;
        let entries = [entry("../../accounts", "Animals", "Pink Floyd")];
        found_by(&server, ALBUMS, "Animals", &container(&entries)).await;

        let failed = mock::client(&server).find_album(&animals()).await;

        assert!(
            matches!(failed, Err(PlexError::Unreachable { .. })),
            "got {failed:?}",
        );
        assert_eq!(
            2,
            mock::asked(&server).await.len(),
            "the key reaches no request path",
        );
    }

    fn animals() -> HeldAlbum {
        album(
            "Animals",
            &[
                "Pink Floyd/Animals/01 Dogs.flac",
                "Pink Floyd/Animals/02 Pigs.flac",
                "Pink Floyd/Animals/03 Sheep.flac",
            ],
        )
    }

    fn album(title: &str, files: &[&str]) -> HeldAlbum {
        let files: Vec<String> = files.iter().map(|file| format!("/music/{file}")).collect();
        HeldAlbum::new(
            title.to_owned(),
            "Pink Floyd".to_owned(),
            &files,
            &[PathBuf::from("/music")],
        )
    }

    fn artist(name: &str, albums: Vec<HeldAlbum>) -> HeldArtist {
        HeldArtist::new(name.to_owned(), albums)
    }

    fn entry(key: &str, title: &str, artist: &str) -> Value {
        json!({ "ratingKey": key, "title": title, "parentTitle": artist })
    }

    fn unnamed() -> EntryRow {
        serde_json::from_value(json!({})).expect("an entry row")
    }

    fn playing(file: &str) -> Value {
        json!({ "Media": [{ "Part": [{ "file": format!("/Music/{file}") }] }] })
    }

    fn container(entries: &[Value]) -> String {
        json!({ "MediaContainer": { "size": entries.len(), "Metadata": entries } }).to_string()
    }

    async fn found_by(server: &MockServer, kind: &str, title: &str, body: &str) {
        Mock::given(method("GET"))
            .and(path("/library/sections/7/search"))
            .and(query_param("type", kind))
            .and(query_param("title", title))
            .respond_with(mock::json_answer(body))
            .mount(server)
            .await;
    }

    async fn tracks(server: &MockServer, key: &str, files: &[&str]) {
        let tracks: Vec<_> = files.iter().map(|file| playing(file)).collect();
        mock::answers(
            server,
            &format!("/library/metadata/{key}/children"),
            &container(&tracks),
        )
        .await;
    }
}
