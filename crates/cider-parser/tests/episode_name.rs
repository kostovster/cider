// allow-reason: tests read a name they hold as naming an episode; one that does not should crash the test loudly.
#![allow(clippy::panic)]

use cider_core::{Episode, EpisodeIndex};
use cider_parser::{
    EpisodeName, EpisodeNumbers, episode_name_of, parse, series_title_of, series_year_of,
};
use proptest::prelude::*;

const ROKU_TAIL: &str = "1080p.ROKU.WEB-DL.AAC2.0.H.264";
const MVGROUP_TAIL: &str = "1080p.WEB.x264.AC3.MVGroup.org";

const GREAT_GREEK_MYTHS: [(u16, u16, &str); 40] = [
    (1, 1, "Zeus and the Conquest of Power"),
    (1, 2, "Zeus in Love"),
    (1, 3, "Prometheus, The Rebel of Olympus"),
    (1, 4, "Hades, A Reluctant King"),
    (1, 5, "Athena, Armed Wisdom"),
    (1, 6, "Apollo, Shadow and Light"),
    (1, 7, "Aphrodite, Dictated by Desire"),
    (1, 8, "Dionysus, An Outsider in the City"),
    (1, 9, "Hermes, The Impenetrable Messenger"),
    (1, 10, "Tartarus, The Damned of the Earth"),
    (1, 11, "Psyche, Beauty and the Beast"),
    (1, 12, "Perseus, The Look of Death"),
    (1, 13, "Orpheus, A Hymn of Impossible Love"),
    (1, 14, "Medea, Murderous Love"),
    (1, 15, "Bellerophon, The Man Who Wanted to be a God"),
    (1, 16, "Theseus, The Ravages of Oversight"),
    (1, 17, "Dedalus and Icarus, A Shattered Dream"),
    (1, 18, "Heracles, The Man Who Became a God"),
    (1, 19, "Oedipus, The Riddle Solver"),
    (1, 20, "Antigone, The Woman Who Said No"),
    (2, 1, "The Apple of Discord"),
    (2, 2, "Time for Sacrifice"),
    (2, 3, "The Wrath of Achilles"),
    (2, 4, "The Blood of the Goddess"),
    (2, 5, "Hector at the Gates"),
    (2, 6, "The Fall of Patroclus"),
    (2, 7, "The Shield of Hephaestus"),
    (2, 8, "Priam Begs for His Son"),
    (2, 9, "The Wooden Horse"),
    (2, 10, "Troy in Flames"),
    (3, 1, "On Odysseus' Trail"),
    (3, 2, "The Man Who Defied the Gods"),
    (3, 3, "The Cyclops' Curse"),
    (3, 4, "The Island of Circe"),
    (3, 5, "Voices of the Sirens"),
    (3, 6, "Between Scylla and Charybdis"),
    (3, 7, "The Cattle of the Sun"),
    (3, 8, "Calypso's Prisoner"),
    (3, 9, "Ithaca at Last"),
    (3, 10, "The Bow of the King"),
];

#[test]
fn a_name_counts_the_episodes_it_numbers() {
    for (name, count) in [
        ("Silo - S01E01 SDTV", 1),
        ("Silo.S01E03.Machines.1080p.WEB-DL.x264-GRP", 1),
        ("Silo - S01E01-E02 WEBDL-480p", 2),
        ("Silo.S01E01E02E03.720p.WEB-DL.x264-GRP", 3),
        ("Silo.S01E01-E10.720p.WEB-DL.x264-GRP", 10),
    ] {
        let Some(read) = episode_name_of(name) else {
            panic!("{name} names an episode");
        };
        assert_eq!(count, read.episode_count(), "{name}");
    }
}

#[test]
fn a_release_reads_the_title_between_its_marker_and_its_tags() {
    assert_eq!(
        [
            Some("Hades A Reluctant King".to_owned()),
            Some("Psyche Beauty and the Beast".to_owned()),
        ],
        [
            "Great.Greek.Myths.2015.S01E03.Hades.A.Reluctant.King.1080p.ROKU.WEB-DL.AAC2.0.H.264",
            "Great.Greek.Myths.S02E01.Psyche.Beauty.and.the.Beast.1080p.WEB.x264.AC3.MVGroup.org",
        ]
        .map(title_of),
        "the ROKU and MVGroup names read the words after their marker",
    );
}

#[test]
fn every_marker_form_reads_the_title_after_it() {
    for name in [
        "Show.S01E03.Hades.1080p.WEB-DL-GRP",
        "Show S01 E03 Hades 1080p WEB-DL",
        "Show 1x03 Hades 720p HDTV",
        "Show Season 1 Episode 3 Hades 1080p WEB-DL",
        "Show - S01E03 - Hades - 1080p WEB-DL",
        "Show.S01E03.Hades.2019.1080p.WEB-DL",
    ] {
        assert_eq!(
            (Some("Hades".to_owned()), Some(EpisodeNumbers::one(1, 3))),
            (title_of(name), numbered(name)),
            "{name} reads S01E03 titled Hades",
        );
    }
}

#[test]
fn a_name_with_nothing_between_marker_and_tags_reads_no_title() {
    assert_eq!(
        (None, Some(EpisodeNumbers::one(1, 3))),
        (
            title_of("Show.S01E03.1080p.WEB-DL-GRP"),
            numbered("Show.S01E03.1080p.WEB-DL-GRP")
        ),
        "a marker running straight into its tags names the episode untitled",
    );
}

#[test]
fn a_name_with_no_tag_after_its_marker_reads_no_title() {
    assert_eq!(
        (None, Some(EpisodeNumbers::one(1, 3))),
        (title_of("Show.S01E03.Title"), numbered("Show.S01E03.Title")),
        "with no tag the title cannot be told from the group",
    );
}

#[test]
fn a_multi_episode_name_reads_no_title() {
    let name = "Show.S01E03E04.Hades.and.Orpheus.1080p.WEB-DL";
    assert_eq!(
        (None, EpisodeNumbers::new(1, vec![3, 4])),
        (title_of(name), numbered(name)),
        "a name numbering two episodes is read by number alone",
    );
}

#[test]
fn a_name_naming_no_episode_reads_nothing() {
    assert_eq!(
        [None, None, None],
        [
            "Show.S01.1080p.WEB-DL",
            "Some.Movie.2019.1080p.BluRay",
            &format!("Show.S01E03.{}.1080p", "x".repeat(5 * 1024)),
        ]
        .map(episode_name_of),
        "a season pack, a movie and a name past the 4 KiB limit name no episode",
    );
}

#[test]
fn a_series_title_holding_a_year_reads_its_episode_title() {
    let name = "Blade.Runner.2099.2026.S01E01.The.Replicant.Question.1080p.WEB.H264-CAKES";
    assert_eq!(
        (
            "Blade Runner 2099".to_owned(),
            Some(2026),
            Some("The Replicant Question".to_owned()),
            Some(EpisodeNumbers::one(1, 1)),
        ),
        (
            series_title_of(name),
            series_year_of(name),
            title_of(name),
            numbered(name),
        ),
        "the series keeps its year-like word, the first-air year is 2026, and the episode reads its title",
    );
}

#[test]
fn a_file_takes_its_downloads_title_only_for_the_same_episodes() {
    let download =
        name_of("Great.Greek.Myths.2015.S01E03.Hades.A.Reluctant.King.1080p.ROKU.WEB-DL");
    assert_eq!(
        [
            Some("Hades A Reluctant King".to_owned()),
            None,
            Some("Prometheus".to_owned()),
        ],
        [
            "S01E03.1080p.WEB-DL",
            "S01E04.1080p.WEB-DL",
            "S01E03.Prometheus.1080p.WEB-DL",
        ]
        .map(|file| {
            name_of(file)
                .titled_by(&download)
                .title()
                .map(str::to_owned)
        }),
        "an untitled file of the same episode takes the title; another episode or a titled file keeps its own",
    );
}

#[test]
fn every_great_greek_myths_release_lands_on_the_episode_its_title_names() {
    let index = great_greek_myths();
    let roku: [(u16, &str, u16); 20] = [
        (1, "Zeus.and.the.Conquest.of.Power", 1),
        (2, "Zeus.in.Love", 2),
        (3, "Hades.A.Reluctant.King", 4),
        (4, "Orpheus.A.Hymn.of.Impossible.Love", 13),
        (5, "Theseus.The.Ravages.of.Oversight", 16),
        (6, "Prometheus.The.Rebel.of.Olympus", 3),
        (7, "Apollo.Shadow.and.Light", 6),
        (8, "Dionysus.An.Outsider.in.the.City", 8),
        (9, "Dedalus.and.Icarus.A.Shattered.Dream", 17),
        (10, "Athena.Armed.Wisdom", 5),
        (11, "Aphrodite.Dictated.by.Desire", 7),
        (12, "Hermes.The.Impenetrable.Messenger", 9),
        (13, "Psyche.Beauty.and.the.Beast", 11),
        (14, "Bellerophon.The.Man.Who.Wanted.to.be.a.God", 15),
        (15, "Perseus.The.Look.of.Death", 12),
        (16, "Medea.Murderous.Love", 14),
        (17, "Heracles.The.Man.Who.Became.a.God", 18),
        (18, "Oedipus.The.Riddle.Solver", 19),
        (19, "Antigone.The.Woman.Who.Said.No", 20),
        (20, "Tartarus.The.Damned.of.the.Earth", 10),
    ];
    for (number, title, lands_on) in roku {
        let name = format!("Great.Greek.Myths.2015.S01E{number:02}.{title}.{ROKU_TAIL}");
        assert_eq!(
            EpisodeNumbers::one(1, lands_on),
            name_of(&name).episodes_in(&index),
            "{name} lands on S01E{lands_on:02}",
        );
    }
}

#[test]
fn every_mvgroup_season_two_release_lands_on_season_one_by_its_title() {
    let index = great_greek_myths();
    let mvgroup: [(u16, &str, u16); 7] = [
        (1, "Psyche.Beauty.and.the.Beast", 11),
        (2, "Perseus.The.Look.of.Death", 12),
        (3, "Orpheus.An.Hymn.of.Impossible.Love", 13),
        (4, "Medea.Murderous.Love", 14),
        (5, "Bellerophon.The.Man.Who.Wanted.to.be.a.God", 15),
        (6, "Theseus.The.Ravages.of.Oversight", 16),
        (7, "Daedalus.and.Icarus.A.Shattered.Dream", 17),
    ];
    for (number, title, lands_on) in mvgroup {
        let name = format!("Great.Greek.Myths.S02E{number:02}.{title}.{MVGROUP_TAIL}");
        assert_eq!(
            EpisodeNumbers::one(1, lands_on),
            name_of(&name).episodes_in(&index),
            "{name} lands on S01E{lands_on:02}",
        );
    }
}

#[test]
fn an_untitled_multi_episode_or_special_name_lands_by_number() {
    let index = great_greek_myths();
    assert_eq!(
        [
            Some(EpisodeNumbers::one(1, 3)),
            EpisodeNumbers::new(1, vec![3, 4]),
            Some(EpisodeNumbers::one(0, 1)),
        ],
        [
            "Great.Greek.Myths.S01E03.1080p.WEB-DL",
            "Great.Greek.Myths.S01E03E04.Hades.A.Reluctant.King.1080p.WEB-DL",
            "Great.Greek.Myths.S00E01.Hades.A.Reluctant.King.1080p.WEB-DL",
        ]
        .map(|name| Some(name_of(name).episodes_in(&index))),
        "no title, two episodes and a special all go by number",
    );
}

proptest! {
    #[test]
    fn any_name_numbers_what_parse_numbers(name in "\\PC{0,80}") {
        prop_assert_eq!(
            parse(&name).episode_numbers(),
            episode_name_of(&name).map(|reading| reading.episodes_in(&unindexed())),
            "{}", name,
        );
    }
}

fn title_of(name: &str) -> Option<String> {
    episode_name_of(name).and_then(|reading| reading.title().map(str::to_owned))
}

fn numbered(name: &str) -> Option<EpisodeNumbers> {
    episode_name_of(name).map(|reading| reading.episodes_in(&unindexed()))
}

fn name_of(name: &str) -> EpisodeName {
    episode_name_of(name).unwrap_or_else(|| panic!("{name} names an episode"))
}

fn great_greek_myths() -> EpisodeIndex {
    let episodes: Vec<(u16, Episode)> = GREAT_GREEK_MYTHS
        .iter()
        .map(|&(season, number, title)| {
            (
                season,
                Episode {
                    id: 0,
                    series_id: 0,
                    season_id: i64::from(season),
                    number,
                    absolute_number: None,
                    title: Some(title.to_owned()),
                    aired_at: None,
                    monitored: true,
                },
            )
        })
        .collect();
    episodes
        .iter()
        .map(|(season, episode)| (*season, episode))
        .collect()
}

fn unindexed() -> EpisodeIndex {
    std::iter::empty::<(u16, &Episode)>().collect()
}
