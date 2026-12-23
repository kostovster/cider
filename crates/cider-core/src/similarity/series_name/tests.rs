use super::{
    SeriesAlias, SeriesAliasError, SeriesTitleKey, TitledSeries, release_names_the_series,
    series_years_agree,
};

// A table of the rule's accepting shapes; the ciderd loop tests over the fixture itself are the corpus's authority.
const CORPUS_SERIES_NAMES: &[(&str, Option<u16>, &str)] = &[
    ("Fallout", Some(2024), "Fallout 2024"),
    ("House of the Dragon", Some(2022), "House of the Dragon"),
    ("Lanterns", Some(2026), "Lanterns 2026"),
    ("Lanterns", Some(2026), "Lanterns"),
    ("MobLand", Some(2025), "MobLand"),
    ("President Curtis", Some(2026), "President Curtis"),
    ("Rick and Morty", Some(2013), "Rick And Morty"),
    ("Rick and Morty", Some(2013), "Rick and Morty /"),
    ("Rick and Morty", Some(2013), "Rick and Morty"),
    ("Secret Level", Some(2024), "Secret Level"),
    ("South Park", Some(1997), "South Park"),
    (
        "Star Trek: Strange New Worlds",
        Some(2022),
        "Star Trek Strange New Worlds",
    ),
    ("Star Wars: Visions", Some(2021), "Star Wars Visions"),
    ("Terminator Zero", Some(2024), "Terminator Zero"),
    ("The Gentlemen", Some(2024), "The Gentlemen 2024"),
    ("The Gentlemen", Some(2024), "The Gentlemen"),
    ("The Terror", Some(2018), "The Terror"),
    (
        "Gordon Ramsay: Uncharted",
        Some(2019),
        "Gordon Ramsay Uncharted",
    ),
    ("The Mighty Nein", Some(2025), "The Mighty Nein /"),
    ("X-Men '97", Some(2024), "X-Men '97 /"),
    ("X-Men '97", Some(2024), "X-Men '97"),
    ("X-Men '97", Some(2024), "X-Men 97"),
    ("X-Men '97", Some(2024), "X-men 97 2024"),
    ("Ugly Americans", Some(2010), "Ugly Americans /"),
    ("Ugly Americans", Some(2010), "Ugly Americans"),
    ("Silo", Some(2023), "Silo (2023)"),
    ("Silo", Some(2023), "Silo 2023"),
    ("Silo", Some(2023), "Silo"),
    ("Cape Fear", Some(2026), "Cape Fear"),
    ("Lucky", Some(2026), "Lucky 2026"),
    ("Samurai Jack", Some(2001), "Samurai Jack"),
    ("Stranger Things", Some(2016), "Stranger Things"),
    ("The Office (US)", Some(2005), "The Office US"),
    ("The Office", Some(2005), "The Office US"),
    ("Doctor Who", Some(2005), "Doctor Who 2005"),
    ("Doctor Who (2005)", Some(2005), "Doctor Who 2005"),
    ("The Terror", Some(2018), "The Terror 2018"),
    (
        "Marvel's Agents of S.H.I.E.L.D.",
        Some(2013),
        "Marvels Agents of S H I E L D",
    ),
    (
        "Marvel's Agents of S.H.I.E.L.D.",
        Some(2013),
        "Marvels Agents of SHIELD",
    ),
    ("Grey's Anatomy", Some(2005), "Greys Anatomy"),
    (
        "Law & Order: Special Victims Unit",
        Some(1999),
        "Law and Order Special Victims Unit",
    ),
    ("Mr. Robot", Some(2015), "Mr Robot"),
    ("The Terror", Some(2018), "the terror"),
    (
        "Stranger Things",
        Some(2016),
        "Очень странные дела / Stranger Things /",
    ),
];

const CORPUS_OTHER_SHOW_NAMES: &[(&str, Option<u16>, &str)] = &[
    (
        "The Terror",
        Some(2018),
        "Outback Terror The Falconio Murder",
    ),
    (
        "The Terror",
        Some(2018),
        "Turning Point 9 11 and the War on Terror",
    ),
    ("The Terror", Some(2018), "The Ghost Town Terror"),
    (
        "Stranger Things",
        Some(2016),
        "Stranger Things Tales from 85",
    ),
    ("Lanterns", Some(2026), "Outrageous Pumpkins"),
    ("The Walking Dead", Some(2010), "The Walking Dead Dead City"),
    (
        "The Walking Dead",
        Some(2010),
        "The Walking Dead Daryl Dixon",
    ),
    ("Rick and Morty", Some(2013), "Rick and Morty The Anime"),
    (
        "Law & Order",
        Some(1990),
        "Law and Order Special Victims Unit",
    ),
    ("Lost", Some(2004), "Lost in Space 2018"),
    ("The Terror", Some(2018), "Terror Lake Drive"),
    ("Doctor Who", Some(2005), "Doctor Who 1963"),
    ("The Office (US)", Some(2005), "The Office UK"),
    (
        "Stranger Things",
        Some(2016),
        "Очень странные дела: Байки из 85-го / Stranger Things: Tales from '85 /",
    ),
];

const fn series(title: &str, year: Option<u16>) -> TitledSeries<'_> {
    aliased(title, year, &[])
}

const fn aliased<'series>(
    title: &'series str,
    year: Option<u16>,
    aliases: &'series [SeriesAlias],
) -> TitledSeries<'series> {
    TitledSeries {
        title,
        original_title: None,
        year,
        aliases,
    }
}

fn alias(title: &str, year: Option<u16>) -> SeriesAlias {
    SeriesAlias::new(title, year).expect("a valid alias")
}

#[test]
fn corpus_shaped_names_of_the_series_name_it() {
    let refused: Vec<String> = CORPUS_SERIES_NAMES
        .iter()
        .filter(|(title, year, name)| !release_names_the_series(series(title, *year), name))
        .map(|(title, year, name)| format!("{title} ({year:?}) <- {name:?}"))
        .collect();
    assert!(
        refused.is_empty(),
        "releases of the series were refused:\n{}",
        refused.join("\n"),
    );
}

#[test]
fn corpus_shaped_names_of_other_shows_do_not_name_the_series() {
    let accepted: Vec<String> = CORPUS_OTHER_SHOW_NAMES
        .iter()
        .filter(|(title, year, name)| release_names_the_series(series(title, *year), name))
        .map(|(title, year, name)| format!("{title} ({year:?}) <- {name:?}"))
        .collect();
    assert!(
        accepted.is_empty(),
        "releases of other shows were accepted:\n{}",
        accepted.join("\n"),
    );
}

#[test]
fn a_release_named_after_the_original_title_names_the_series() {
    let money_heist = TitledSeries {
        title: "Money Heist",
        original_title: Some("La casa de papel"),
        year: Some(2017),
        aliases: &[],
    };
    for (expected, name) in [
        (true, "La Casa de Papel"),
        (true, "Money Heist"),
        // The alias is a whole title too: extending it is another show.
        (false, "La Casa de Papel Corea"),
    ] {
        assert_eq!(
            expected,
            release_names_the_series(money_heist, name),
            "whether {name:?} names Money Heist",
        );
    }
}

#[test]
fn a_year_beside_the_title_must_agree_with_the_first_air_year() {
    for (expected, title, year, name) in [
        // ±1 absorbs a premiere that straddles the new year; beyond it the
        // year names another series of the same title.
        (
            true,
            "Battlestar Galactica",
            Some(2004),
            "Battlestar Galactica 2003",
        ),
        (
            false,
            "Battlestar Galactica",
            Some(2004),
            "Battlestar Galactica 1978",
        ),
        // With no first-air year on record there is nothing to contradict.
        (
            true,
            "Battlestar Galactica",
            None,
            "Battlestar Galactica 1978",
        ),
        // A year the library title carries stands in for a missing one.
        (false, "Doctor Who (2005)", None, "Doctor Who 1963"),
    ] {
        assert_eq!(
            expected,
            release_names_the_series(series(title, year), name),
            "whether {name:?} names {title} ({year:?})",
        );
    }
}

#[test]
fn a_country_the_library_title_carries_pins_the_release() {
    for (expected, title, name) in [
        // Omitting the library's qualifier is fine; contradicting it is not.
        (true, "The Office (US)", "The Office"),
        (false, "The Office (US)", "The Office AU"),
        // A code outside the scene set is still the library's own qualifier.
        (true, "Stromberg (DE)", "Stromberg DE"),
        (true, "Stromberg (DE)", "Stromberg"),
        // A parenthesised tail that is neither a year nor a code is title
        // words.
        (false, "Cosmos (A Spacetime Odyssey)", "Cosmos"),
    ] {
        assert_eq!(
            expected,
            release_names_the_series(series(title, None), name),
            "whether {name:?} names {title}",
        );
    }
}

#[test]
fn a_franchise_before_the_series_title_is_another_show_by_design() {
    // Deliberate, like the movie rule's leading-word refusal: nothing tells
    // `Star Wars Andor` from `The Ghost Town Terror`, where the leading words
    // really do name another show. Only articles may precede the title.
    assert!(
        !release_names_the_series(series("Andor", Some(2022)), "Star Wars Andor"),
        "a franchise prefix names another show",
    );
    assert!(
        release_names_the_series(series("Office", None), "The Office"),
        "an article may precede the title",
    );
}

#[test]
fn a_possessive_split_at_its_apostrophe_folds_back_to_its_word() {
    for (title, name) in [
        ("Grey's Anatomy", "Grey s Anatomy"),
        (
            "Marvel's Agents of S.H.I.E.L.D.",
            "Marvel s Agents of S H I E L D",
        ),
    ] {
        assert!(
            release_names_the_series(series(title, None), name),
            "{name:?} names {title}",
        );
    }
}

#[test]
fn a_title_that_is_itself_a_year_is_matched_as_title_words() {
    assert!(
        release_names_the_series(series("1883", Some(2021)), "1883"),
        "the title 1883 names the series 1883",
    );
    assert!(
        !release_names_the_series(series("1883", Some(2021)), "1923"),
        "another year-shaped title names another series",
    );
}

#[test]
fn a_title_ending_in_a_year_like_word_keeps_it_as_a_title_word() {
    for (expected, name) in [
        (true, "Blade Runner 2099"),
        (true, "Blade Runner 2099 2026"),
        (false, "Blade Runner 2026"),
        (false, "Blade Runner"),
    ] {
        assert_eq!(
            expected,
            release_names_the_series(series("Blade Runner 2099", Some(2026)), name),
            "whether {name:?} names Blade Runner 2099",
        );
    }
}

#[test]
fn an_empty_name_or_an_unfoldable_title_names_nothing() {
    for (title, name) in [
        ("The Terror", ""),
        ("The Terror", " / "),
        ("...", "The Terror"),
    ] {
        assert!(
            !release_names_the_series(series(title, None), name),
            "{name:?} does not name {title:?}",
        );
    }
}

#[test]
fn a_release_named_after_an_alias_names_the_series() {
    let aliases = [alias("Great Greek Myths The Iliad", Some(2019))];
    let myths = aliased("Great Greek Myths", Some(2016), &aliases);
    for (expected, name) in [
        (true, "Great Greek Myths The Iliad 2019"),
        (true, "Great Greek Myths The Iliad"),
        // The alias is a whole title: extending it is another show.
        (false, "Great Greek Myths The Iliad Extended 2019"),
        // A year beside the alias is read against the alias's own year.
        (true, "Great Greek Myths The Iliad 2020"),
        (false, "Great Greek Myths The Iliad 2016"),
        (false, "Great Greek Myths The Iliad 2022"),
        // The display title keeps the first-air year.
        (true, "Great Greek Myths 2015"),
        (false, "Great Greek Myths 2019"),
    ] {
        assert_eq!(
            expected,
            release_names_the_series(myths, name),
            "whether {name:?} names Great Greek Myths with its Iliad alias",
        );
    }
}

#[test]
fn a_yearless_alias_admits_any_year_beside_it() {
    let aliases = [alias("Great Greek Myths The Odyssey", None)];
    let myths = aliased("Great Greek Myths", Some(2016), &aliases);
    for (expected, name) in [
        (true, "Great Greek Myths The Odyssey 2020"),
        (true, "Great Greek Myths The Odyssey 1990"),
        (true, "Great Greek Myths The Odyssey"),
        (false, "Great Greek Myths 2019"),
    ] {
        assert_eq!(
            expected,
            release_names_the_series(myths, name),
            "whether {name:?} names Great Greek Myths with a yearless Odyssey alias",
        );
    }
}

#[test]
fn a_series_is_named_in_the_year_of_the_title_naming_the_release() {
    let aliases = [
        alias("Great Greek Myths The Iliad", Some(2019)),
        alias("Great Greek Myths The Odyssey", None),
    ];
    let myths = aliased("Great Greek Myths", Some(2016), &aliases);
    for (expected, name, year) in [
        (true, "Great Greek Myths 2016", 2016),
        (true, "Great Greek Myths The Iliad 2019", 2019),
        // The display title's year is not the alias's, nor the other way round.
        (false, "Great Greek Myths The Iliad 2016", 2016),
        (false, "Great Greek Myths 2019", 2019),
        // Within ±1 the title names the release, but not in exactly that year.
        (false, "Great Greek Myths The Iliad 2020", 2020),
        // A yearless alias carries no year to be named in.
        (false, "Great Greek Myths The Odyssey 2020", 2020),
    ] {
        assert_eq!(
            expected,
            myths.is_named_in_year(name, year),
            "whether Great Greek Myths is named in {year} by {name:?}",
        );
    }
}

#[test]
fn a_series_without_a_first_air_year_is_named_in_the_year_its_title_carries() {
    let undated = series("Doctor Who (2005)", None);
    let dated = series("Doctor Who", Some(2005));
    for (series, label) in [(undated, "Doctor Who (2005)"), (dated, "Doctor Who 2005")] {
        for (expected, name, year) in [
            (true, "Doctor Who 2005", 2005),
            // Within ±1 the title names the release, but not in exactly that year.
            (false, "Doctor Who 2006", 2006),
        ] {
            assert_eq!(
                expected,
                series.is_named_in_year(name, year),
                "whether {label} is named in {year} by {name:?}",
            );
        }
    }
}

#[test]
fn an_alias_keeps_its_title_trimmed_and_collapsed() {
    let alias = alias("  Great  Greek\tMyths   The Iliad ", Some(2019));
    assert_eq!(
        ("Great Greek Myths The Iliad", Some(2019)),
        (alias.title(), alias.year()),
        "an alias stores its title with its whitespace trimmed and collapsed, and its year",
    );
}

#[test]
fn an_alias_refuses_a_title_with_no_word() {
    for title in ["", "   ", "...", " - / "] {
        assert_eq!(
            Err(SeriesAliasError::Empty),
            SeriesAlias::new(title, None),
            "{title:?} holds no word",
        );
    }
}

#[test]
fn an_alias_refuses_a_title_past_512_bytes() {
    assert_eq!(
        (Err(SeriesAliasError::TooLong), true),
        (
            SeriesAlias::new(&"x".repeat(513), None),
            SeriesAlias::new(&"x".repeat(512), None).is_ok(),
        ),
        "an alias of 513 bytes is refused and one of 512 is kept",
    );
}

#[test]
fn an_alias_refuses_a_parenthesised_year_or_country() {
    for title in [
        "Great Greek Myths (2019)",
        "The Office (US)",
        "Stromberg (de)",
    ] {
        assert_eq!(
            Err(SeriesAliasError::CarriesQualifier),
            SeriesAlias::new(title, None),
            "{title:?} carries its qualifier in parentheses",
        );
    }
    assert!(
        SeriesAlias::new("Cosmos (A Spacetime Odyssey)", None).is_ok(),
        "a parenthesised tail that is neither a year nor a country is title words",
    );
}

#[test]
fn an_alias_refuses_a_year_that_is_not_four_digits() {
    for year in [0, 999, 10_000] {
        assert_eq!(
            Err(SeriesAliasError::BadYear(year)),
            SeriesAlias::new("Great Greek Myths The Iliad", Some(year)),
            "{year} is not a four-digit year",
        );
    }
    for year in [1000, 9999] {
        assert!(
            SeriesAlias::new("Great Greek Myths The Iliad", Some(year)).is_ok(),
            "{year} is a four-digit year",
        );
    }
}

#[test]
fn a_title_key_drops_articles_qualifiers_dots_and_case() {
    assert_eq!(
        (
            SeriesTitleKey::of("Iliad"),
            SeriesTitleKey::of("SHIELD"),
            SeriesTitleKey::of("doctor who"),
        ),
        (
            SeriesTitleKey::of("The Iliad"),
            SeriesTitleKey::of("S.H.I.E.L.D."),
            SeriesTitleKey::of("Doctor Who (2005)"),
        ),
        "a leading article, the dots of an acronym, a parenthesised year and case do not \
             change a key",
    );
    assert_ne!(
        SeriesTitleKey::of("The Iliad"),
        SeriesTitleKey::of("The Odyssey"),
        "two titles of different words have different keys",
    );
}

#[test]
fn an_alias_collides_with_a_series_a_name_of_either_could_name() {
    let iliad_elsewhere = [alias("Great Greek Myths The Iliad", Some(2016))];
    for (expected, alias, other, case) in [
        (
            true,
            alias("The Office US", None),
            series("The Office (US)", None),
            "the alias read as a release names the other series",
        ),
        (
            true,
            alias("Doctor Who 2005", None),
            series("Doctor Who", Some(2005)),
            "a year in the alias's words is a qualifier of the other title",
        ),
        (
            true,
            alias("Doctor Who", Some(1963)),
            series("Doctor Who (2005)", None),
            "the other title read as a release names the alias, years ignored",
        ),
        (
            true,
            alias("Great Greek Myths The Iliad", Some(2019)),
            aliased("Myths", None, &iliad_elsewhere),
            "the other series holds the same alias with another year",
        ),
        (
            false,
            alias("The Office UK", None),
            series("The Office (US)", None),
            "the other title's country pins another show",
        ),
        (
            false,
            alias("Great Greek Myths The Iliad", Some(2019)),
            series("Great Greek Myths", Some(2016)),
            "the alias extends the other title by words",
        ),
    ] {
        assert_eq!(expected, alias.collides_with(other), "{case}");
    }
}

#[cfg(feature = "serde")]
#[test]
fn a_deserialised_alias_passes_the_constructor() {
    let kept: SeriesAlias = serde_json::from_str(r#"{"title":" The  Iliad ","year":2019}"#)
        .expect("a valid alias deserialises");
    assert_eq!(
        (
            alias("The Iliad", Some(2019)),
            true,
            Some(r#"{"title":"The Iliad","year":2019}"#.to_owned()),
        ),
        (
            kept.clone(),
            serde_json::from_str::<SeriesAlias>(r#"{"title":"The Iliad (2019)","year":null}"#)
                .is_err(),
            serde_json::to_string(&kept).ok(),
        ),
        "deserialising runs the constructor, and an alias serialises as its title and year",
    );
}

#[test]
fn series_years_agree_within_one_year_or_when_either_is_unknown() {
    for (expected, series_year, written_year) in [
        (true, Some(2005), Some(2005)),
        (true, Some(2005), Some(2006)),
        (true, Some(2005), Some(2004)),
        (false, Some(2005), Some(2007)),
        (false, Some(2005), Some(1963)),
        (true, None, Some(1963)),
        (true, Some(2005), None),
    ] {
        assert_eq!(
            expected,
            series_years_agree(series_year, written_year),
            "whether {written_year:?} agrees with {series_year:?}",
        );
    }
}
