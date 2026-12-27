use super::{
    AlbumGenres, BROAD_KEYS, Genre, GenreSource, GenreSources, LISTED, NAMES, VotedGenre,
    genres_of_songs, key_of,
};

fn genre(name: &str) -> Genre {
    Genre::named_by_musicbrainz(name).expect("a genre")
}

fn voted(genres: &[(&str, u32)]) -> Vec<VotedGenre> {
    genres
        .iter()
        .map(|&(name, votes)| VotedGenre {
            genre: genre(name),
            votes,
        })
        .collect()
}

fn picked(
    musicbrainz: &[(&str, u32)],
    songs: &[(&str, u32)],
    artist: &[&str],
) -> Option<(GenreSource, Vec<String>)> {
    GenreSources {
        musicbrainz: voted(musicbrainz),
        songs: voted(songs),
        artist: artist.iter().map(|name| genre(name)).collect(),
    }
    .pick()
    .map(|AlbumGenres { genres, source }| {
        let names = genres.iter().map(|genre| genre.name().to_owned()).collect();
        (source, names)
    })
}

fn from(source: GenreSource, names: &[&str]) -> (GenreSource, Vec<String>) {
    (source, names.iter().map(|&name| name.to_owned()).collect())
}

#[test]
fn every_name_of_the_list_is_its_own_genre() {
    let names: Vec<&str> = NAMES
        .lines()
        .filter(|line| !line.starts_with('#'))
        .collect();
    let folded_alike: Vec<&str> = names
        .iter()
        .filter(|name| Genre::listed(name).is_none_or(|genre| genre.name() != **name))
        .copied()
        .collect();

    assert_eq!(2_233, names.len());
    assert_eq!(
        vec!["hypertechno", "kasékò"],
        folded_alike,
        "each stands for the name before it in the list, which differs in a space or an accent",
    );
}

#[test]
fn a_text_names_a_genre_whatever_its_case_accents_spaces_marks_and_and() {
    for (text, name) in [
        ("Drum & Bass", "drum and bass"),
        ("Drum n Bass", "drum and bass"),
        ("drum'n'bass", "drum and bass"),
        ("Drum ’n’ Bass", "drum and bass"),
        ("DRUM AND BASS", "drum and bass"),
        ("Hip-Hop", "hip hop"),
        ("HipHop", "hip hop"),
        ("Trip Hop", "trip hop"),
        ("Synth-Pop", "synth-pop"),
        ("Synthpop", "synth-pop"),
        ("R & B", "r&b"),
        ("Rai", "raï"),
        ("  Deep House ", "deep house"),
    ] {
        assert_eq!(
            Some(name),
            Genre::listed(text).as_ref().map(Genre::name),
            "{text}"
        );
    }
    for text in ["", " - ", "Other", "Drum", "Elektronische Musik", "(17)"] {
        assert_eq!(None, Genre::listed(text), "{text}");
    }
}

#[test]
fn a_name_newer_than_the_list_stays_as_musicbrainz_writes_it() {
    let newer = genre(" Dungeon Garage ");

    assert_eq!("Dungeon Garage", newer.name());
    assert_eq!(genre("dungeon-garage"), newer, "compared folded");
    assert_eq!(None, Genre::listed("Dungeon Garage"));
    assert_eq!(
        "uk garage",
        genre("UK Garage").name(),
        "a listed one is the list's"
    );
    assert_eq!(None, Genre::named_by_musicbrainz(" – "));
}

#[test]
fn a_joined_tag_names_the_genres_its_parts_spell() {
    for (text, names) in [
        (
            "House, Deep House;Techno",
            vec!["house", "deep house", "techno"],
        ),
        ("Electronic / Trip Hop", vec!["electronic", "trip hop"]),
        ("Electronic - Downtempo", vec!["electronic", "downtempo"]),
        (r"Funk\\Soul|Jazz", vec!["funk", "soul", "jazz"]),
        ("Techno, Rap & Banter, techno", vec!["techno"]),
        ("Dance;Pop", vec!["dance", "pop"]),
        ("Drum & Bass", vec!["drum and bass"]),
        ("Hip - Hop", vec!["hip hop"]),
        ("Lo-Fi", vec!["lo-fi"]),
        ("Other", vec![]),
    ] {
        assert_eq!(
            names,
            Genre::in_tag(text)
                .iter()
                .map(Genre::name)
                .collect::<Vec<_>>(),
            "{text}"
        );
    }
}

#[test]
fn a_page_shows_a_name_in_title_case_with_the_usual_capitals() {
    for (name, shown) in [
        ("idm", "IDM"),
        ("uk garage", "UK Garage"),
        ("contemporary r&b", "Contemporary R&B"),
        ("drum and bass", "Drum and Bass"),
        ("lo-fi hip hop", "Lo-Fi Hip Hop"),
        ("hi-nrg", "Hi-NRG"),
        ("2-step", "2-Step"),
        ("black 'n' roll", "Black 'n' Roll"),
        ("the new sound", "The New Sound"),
        ("chanson à texte", "Chanson à Texte"),
        ("raï", "Raï"),
    ] {
        assert_eq!(shown, genre(name).shown());
    }
}

#[test]
fn every_broad_key_is_a_key() {
    for key in BROAD_KEYS {
        assert_eq!(key, key_of(key));
    }
    assert!(LISTED.contains_key("randb"));
    assert!(genre("R&B").is_broad());
    assert!(genre("hip-hop").is_broad());
    assert!(genre("World").is_broad());
    assert!(!genre("indie rock").is_broad());
}

#[test]
fn musicbrainz_names_an_albums_genres_first() {
    assert_eq!(
        Some(from(GenreSource::MusicBrainz, &["jungle", "drum and bass"])),
        picked(
            &[("electronic", 2), ("jungle", 2), ("drum and bass", 1)],
            &[("drum and bass", 2)],
            &[
                "atmospheric drum and bass",
                "drum and bass",
                "hip hop",
                "jungle"
            ],
        ),
        "most votes first, the broad name left out",
    );
    assert_eq!(
        Some(from(
            GenreSource::MusicBrainz,
            &["dub", "dubstep", "electro"]
        )),
        picked(
            &[
                ("dub", 2),
                ("electronic", 1),
                ("dubstep", 1),
                ("electro", 1),
                ("funk", 1)
            ],
            &[],
            &["boom bap", "electronic", "glitch hop"],
        ),
    );
}

#[test]
fn at_equal_votes_the_genre_its_songs_or_its_artist_name_goes_first() {
    let votes = [
        ("tech house", 1),
        ("house", 1),
        ("electro", 1),
        ("breaks", 1),
    ];
    assert_eq!(
        Some(from(
            GenreSource::MusicBrainz,
            &["breaks", "electro", "house"]
        )),
        picked(&votes, &[], &[]),
        "else the alphabet",
    );
    assert_eq!(
        Some(from(
            GenreSource::MusicBrainz,
            &["house", "tech house", "breaks"]
        )),
        picked(&votes, &[("tech house", 1), ("techno", 9)], &["house"]),
    );
}

#[test]
fn its_songs_name_them_where_musicbrainz_names_a_broad_one_at_most() {
    assert_eq!(
        Some(from(GenreSource::Songs, &["downtempo", "chillout"])),
        picked(
            &[("electronic", 1)],
            &[("chillout", 15), ("electronic", 15), ("downtempo", 15)],
            &["downtempo", "electronic", "trip hop"],
        ),
    );
    assert_eq!(
        Some(from(GenreSource::Songs, &["techno", "detroit techno"])),
        picked(
            &[],
            &[("detroit techno", 1), ("techno", 26)],
            &["detroit techno"]
        ),
        "the most frequent first, whatever the artist names",
    );
}

#[test]
fn its_artist_lends_two_where_neither_names_a_fine_one() {
    assert_eq!(
        Some(from(GenreSource::Artist, &["acid jazz", "indietronica"])),
        picked(
            &[],
            &[("hip hop", 13), ("funk", 13)],
            &[
                "acid jazz",
                "electronic",
                "hip hop",
                "indietronica",
                "instrumental hip hop"
            ],
        ),
    );
}

#[test]
fn a_broad_name_counts_only_where_no_source_has_a_finer_one() {
    assert_eq!(
        Some(from(GenreSource::MusicBrainz, &["funk", "jazz"])),
        picked(&[("jazz", 1), ("funk", 1)], &[("r&b", 11)], &["soul"]),
    );
    assert_eq!(
        Some(from(GenreSource::Songs, &["hip hop"])),
        picked(&[], &[("hip hop", 12)], &["electronic"]),
    );
    assert_eq!(
        Some(from(GenreSource::Artist, &["electronica", "funk"])),
        picked(&[], &[], &["electronica", "funk", "hip hop", "reggae"]),
    );
    assert_eq!(None, picked(&[], &[], &[]));
}

#[test]
fn a_song_counts_once_for_each_genre_its_tag_names() {
    let songs = [
        vec!["House".to_owned(), "house; Techno".to_owned()],
        vec!["Techno".to_owned()],
        vec!["Unknown".to_owned()],
        vec![],
    ];

    assert_eq!(
        voted(&[("house", 1), ("techno", 2)]),
        genres_of_songs(&songs)
    );
}

#[test]
fn a_source_reads_back_from_its_stored_text() {
    for source in [
        GenreSource::MusicBrainz,
        GenreSource::Songs,
        GenreSource::Artist,
    ] {
        assert_eq!(Some(source), GenreSource::parse(source.as_str()));
    }
    assert_eq!(None, GenreSource::parse("discogs"));
}
