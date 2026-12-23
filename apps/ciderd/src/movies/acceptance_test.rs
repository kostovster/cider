#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use cider_core::{ImdbId, TitledWork};

use super::release_is_the_movie;
use crate::acquire::strategy::Candidate;

const ODYSSEY_IMDB: &str = "tt33764258";

fn accepts(library_title: &str, library_year: Option<u16>, release_title: &str) -> bool {
    accepts_tagged(library_title, library_year, None, release_title, None)
}

fn accepts_tagged(
    library_title: &str,
    library_year: Option<u16>,
    library_imdb: Option<&str>,
    release_title: &str,
    release_imdb: Option<&str>,
) -> bool {
    let imdb = |id: &str| ImdbId::try_from(id).expect("valid imdb id");
    let library_imdb = library_imdb.map(imdb);
    let release_imdb = release_imdb.map(imdb);
    let parsed = cider_parser::parse(release_title);
    release_is_the_movie(
        TitledWork {
            title: library_title,
            year: library_year,
        },
        library_imdb.as_ref(),
        Candidate {
            title: release_title,
            parsed: &parsed,
            imdb_id: release_imdb.as_ref(),
        },
    )
}

#[test]
fn the_odyssey_making_of_is_rejected_for_the_odyssey() {
    // The incident release: grabbed three times, imported as a
    // 22-minute stand-in for a 173-minute film.
    assert!(!accepts(
        "The Odyssey",
        Some(2026),
        "The Odyssey The Making Of An Epic (2026) 1080p WEBRip 5.1-LAMA"
    ));
}

#[test]
fn the_feature_itself_is_accepted() {
    assert!(accepts(
        "The Odyssey",
        Some(2026),
        "The Odyssey (2026) 1080p WEBRip 5.1-LAMA"
    ));
    assert!(accepts(
        "The Odyssey",
        Some(2026),
        "The.Odyssey.2026.2160p.WEB-DL.x265-FLUX"
    ));
}

#[test]
fn a_localised_release_is_accepted_for_the_same_film() {
    // The language run sits between the title and the year.
    assert!(accepts(
        "Amelie",
        Some(2001),
        "Amelie.TRUEFRENCH.2001.1080p.BluRay.x264"
    ));
    assert!(accepts(
        "Downfall",
        Some(2004),
        "Downfall.German.DL.2004.1080p.BluRay"
    ));
    assert!(accepts(
        "Parasite",
        Some(2019),
        "Parasite.MULTi.VFF.2019.2160p.UHD.BluRay.x265"
    ));
    assert!(accepts("Roma", Some(2018), "Roma.VOSTFR.2018.1080p.WEB-DL"));
}

#[test]
fn an_aka_release_is_accepted_for_the_film_it_renames() {
    assert!(accepts(
        "The Wages of Fear",
        Some(1953),
        "The.Wages.of.Fear.AKA.Le.Salaire.de.la.Peur.1953.1080p.BluRay.x264"
    ));
}

#[test]
fn a_title_owning_a_marker_word_is_accepted() {
    assert!(accepts(
        "The Interview",
        Some(2014),
        "The.Interview.2014.1080p.BluRay.x264-SPARKS"
    ));
}

#[test]
fn an_edition_release_is_still_accepted() {
    // The extra-token rule must not cost a legitimate acquisition.
    assert!(accepts(
        "The Lord of the Rings: The Fellowship of the Ring",
        Some(2001),
        "The.Lord.of.the.Rings.The.Fellowship.of.the.Ring.Extended.Edition.2001.1080p.BluRay.x264-GROUP"
    ));
    assert!(accepts(
        "Blade Runner",
        Some(1982),
        "Blade Runner The Final Cut 1982 1080p BluRay"
    ));
}

#[test]
fn a_promo_marker_is_rejected_even_without_extra_title_tokens() {
    // `title_of` cuts at the year, so the marker sits outside the parsed
    // title — the marker set is what catches this one.
    assert!(!accepts(
        "Moana 2",
        Some(2026),
        "Moana 2 Official Trailer 2026 1080p WEB"
    ));
}

#[test]
fn an_article_before_the_library_title_is_still_the_same_film() {
    // A library row titled `Odyssey` must still accept the scene form that
    // spells the article, which the positional rule alone rejected.
    assert!(accepts(
        "Odyssey",
        Some(2026),
        "The.Odyssey.2026.1080p.BluRay.x264"
    ));
}

#[test]
fn an_aka_release_naming_a_sequel_is_rejected() {
    assert!(!accepts(
        "The Godfather",
        Some(1972),
        "The.Godfather.AKA.The.Godfather.Part.II.1972.1080p.BluRay"
    ));
}

#[test]
fn a_film_that_merely_contains_the_library_title_is_rejected() {
    // Position is the rule: `greek`, `italian` and `russian` are all
    // legitimate trailing language tags, so a position-blind check read every
    // one of these as the tracked film.
    assert!(!accepts(
        "Wedding",
        Some(2004),
        "My.Big.Fat.Greek.Wedding.2002.1080p.BluRay"
    ));
    assert!(!accepts(
        "Job",
        Some(1969),
        "The.Italian.Job.2003.1080p.BluRay"
    ));
    assert!(!accepts(
        "Doll",
        Some(2019),
        "Russian.Doll.2019.1080p.WEB-DL"
    ));
}

#[test]
fn an_uncorroborated_aka_release_is_rejected() {
    // Nothing in the words checks an `AKA` claim, so a sequel wears its
    // shape; the year is the independent evidence and there is none here.
    assert!(!accepts(
        "Alien",
        Some(1979),
        "Alien.AKA.Aliens.1080p.BluRay"
    ));
    assert!(!accepts(
        "The Godfather",
        Some(1972),
        "The.Godfather.AKA.The.Godfather.Part.II.1974.1080p.BluRay"
    ));
}

#[test]
fn a_corroborated_aka_release_is_accepted() {
    assert!(accepts(
        "The Handmaiden",
        Some(2016),
        "The.Handmaiden.AKA.Ah-ga-ssi.2016.1080p.BluRay.x264"
    ));
}

#[test]
fn an_unplaceable_title_is_accepted_rather_than_guessed_at() {
    // A localised or alternate title shares no contiguous run with the
    // library title; rejecting it would stop a legitimate acquisition.
    assert!(accepts(
        "The Odyssey",
        Some(2026),
        "Odyssee (2026) 1080p WEB-DL"
    ));
}

#[test]
fn the_namesakes_that_disclaim_the_odyssey_are_rejected() {
    // The disclaimer sits after the year, where no other rule looks.
    for namesake in [
        "The Odyssey 2026 (NOT The Chris Nolan FILM) 1080p WEB-DL HEVC x265 5.1 BONE",
        "The Odyssey 2026 NOT The Chris Nolan FILM 1080p WEB-DL HEVC x265 5 1-BONE",
        "The.Odyssey.2026.720p.TUBI.WEB-DL.AAC2.0-NOtLAN (NOT The Chris Nolan FILM)",
        "the.odyssey.2026.not.the.nolan.film.1080p.web-dl",
    ] {
        assert!(
            !accepts("The Odyssey", Some(2026), namesake),
            "{namesake} disclaims the film past its year, so it is rejected",
        );
    }
}

#[test]
fn a_release_the_indexer_tags_as_another_film_is_rejected() {
    // The Pirate Bay tagged grab 310's upload tt40188305. Its name, stripped
    // of the disclaimer, is a perfect match; the id is what says otherwise.
    assert!(
        !accepts_tagged(
            "The Odyssey",
            Some(2026),
            Some(ODYSSEY_IMDB),
            "The.Odyssey.2026.720p.TUBI.WEB-DL.AAC2.0-NOtLAN",
            Some("tt40188305"),
        ),
        "a release tagged as another film is rejected despite its name",
    );
}

#[test]
fn a_matching_imdb_id_never_rescues_a_wrong_name() {
    // Acceptance is never widened: the id can only reject.
    assert!(
        !accepts_tagged(
            "The Odyssey",
            Some(2026),
            Some(ODYSSEY_IMDB),
            "The Odyssey The Making Of An Epic (2026) 1080p WEBRip 5.1-LAMA",
            Some(ODYSSEY_IMDB),
        ),
        "a making-of tagged with the film's own id is still a making-of",
    );
    assert!(
        !accepts_tagged(
            "The Odyssey",
            Some(2026),
            Some(ODYSSEY_IMDB),
            "The Odyssey 2026 NOT The Chris Nolan FILM 1080p WEB-DL",
            Some(ODYSSEY_IMDB),
        ),
        "a disclaimer tagged with the film's own id is still a disclaimer",
    );
}

#[test]
fn a_matching_or_missing_imdb_id_leaves_the_name_rule_in_charge() {
    let feature = "The.Odyssey.2026.1080p.WEB-DL.x264-GROUP";
    for (library, release) in [
        (Some(ODYSSEY_IMDB), Some(ODYSSEY_IMDB)),
        (Some("tt0133093"), Some("tt133093")),
        (Some(ODYSSEY_IMDB), None),
        (None, Some("tt40188305")),
        (None, None),
    ] {
        assert!(
            accepts_tagged("The Odyssey", Some(2026), library, feature, release),
            "{library:?} / {release:?} is no mismatch, so the feature is accepted",
        );
    }
}

#[test]
fn not_in_the_title_before_the_year_is_the_film_itself() {
    assert!(
        accepts(
            "Not Another Teen Movie",
            Some(2001),
            "Not.Another.Teen.Movie.2001.1080p.BluRay.x264-GROUP"
        ),
        "a title that opens with not is the film, not a disclaimer",
    );
}

#[test]
fn a_scene_group_spelling_not_is_no_disclaimer() {
    // Glued on by a hyphen, the group is one token that merely contains the
    // letters, even when it spells the word outright.
    for release in [
        "The.Odyssey.2026.720p.TUBI.WEB-DL.AAC2.0-NOtLAN",
        "The.Odyssey.2026.1080p.WEB-DL.x264-NOT",
    ] {
        assert!(
            accepts("The Odyssey", Some(2026), release),
            "{release} ends in a group, not a disclaimer, so it is accepted",
        );
    }
}

#[test]
fn a_not_rated_cut_is_no_disclaimer() {
    assert!(
        accepts(
            "Hostel",
            Some(2005),
            "Hostel.2005.NOT.RATED.1080p.BluRay.x264-GROUP"
        ),
        "a NOT RATED cut is the film, not a disclaimer",
    );
}

#[test]
fn not_in_the_film_title_after_a_front_loaded_year_is_the_film_itself() {
    assert!(
        accepts(
            "Do Not Disturb",
            Some(2023),
            "2023.Do.Not.Disturb.1080p.WEB-DL.x264-GROUP"
        ),
        "a not inside the film's own title is the title, not a disclaimer",
    );
    assert!(
        !accepts(
            "Do Not Disturb",
            Some(2023),
            "Do.Not.Disturb.2023.NOT.The.Other.Film.1080p.WEB-DL.x264-GROUP"
        ),
        "a not past the film's own title still disclaims the film",
    );
}
