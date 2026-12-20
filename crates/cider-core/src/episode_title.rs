use crate::{Episode, FileTitle, SPECIALS_SEASON_NUMBER, SeasonNumbers, SlotTitle};

const ARTICLES: [&str; 3] = ["a", "an", "the"];

/// A series' episodes, prepared once to tell which episode a release's title
/// names.
#[derive(Debug)]
pub struct EpisodeIndex {
    episodes: Vec<IndexedEpisode>,
}

/// Which episode a release naming one episode by number and by title is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NamedEpisode {
    /// The episode its number names.
    Numbered,
    /// Another regular episode, the one its title names.
    Titled { season: u16, number: u16 },
}

#[derive(Debug)]
struct IndexedEpisode {
    season: u16,
    number: u16,
    title: Option<SlotTitle>,
}

impl EpisodeIndex {
    /// The index of a series' `episodes`, each under the number
    /// `season_numbers` gives its season id; an episode of an unlisted season
    /// is left out.
    #[must_use]
    pub fn of_series<'episode, I>(season_numbers: &SeasonNumbers, episodes: I) -> Self
    where
        I: IntoIterator<Item = &'episode Episode>,
    {
        episodes
            .into_iter()
            .filter_map(|episode| {
                season_numbers
                    .number_of(episode.season_id)
                    .map(|season| (season, episode))
            })
            .collect()
    }

    /// Which episode a release numbering `season` and episode `number` and
    /// titled `title` is: another only when the numbered episode is a regular,
    /// indexed, titled one its title disagrees with and exactly one other
    /// regular episode's title agrees (case, punctuation, accents and a/an/the
    /// aside, or one letter apart in one long word).
    #[must_use]
    pub fn episode_named(&self, season: u16, number: u16, title: &str) -> NamedEpisode {
        let numbered_title = self
            .episodes
            .iter()
            .find(|episode| episode.season == season && episode.number == number)
            .and_then(|episode| episode.title.as_ref());
        FileTitle::new(&without_articles(title), None)
            .zip(numbered_title)
            .filter(|(release, numbered)| {
                season != SPECIALS_SEASON_NUMBER && !agrees(release, numbered)
            })
            .and_then(|(release, _numbered)| self.only_other_agreeing(&release))
            .unwrap_or(NamedEpisode::Numbered)
    }

    fn only_other_agreeing(&self, release: &FileTitle) -> Option<NamedEpisode> {
        let mut agreeing = self.episodes.iter().filter(|episode| {
            episode.season != SPECIALS_SEASON_NUMBER
                && episode
                    .title
                    .as_ref()
                    .is_some_and(|title| agrees(release, title))
        });
        agreeing
            .next()
            .filter(|_only| agreeing.next().is_none())
            .map(|episode| NamedEpisode::Titled {
                season: episode.season,
                number: episode.number,
            })
    }
}

/// Index each episode under the season number it is paired with.
impl<'episode> FromIterator<(u16, &'episode Episode)> for EpisodeIndex {
    fn from_iter<I>(episodes: I) -> Self
    where
        I: IntoIterator<Item = (u16, &'episode Episode)>,
    {
        Self {
            episodes: episodes
                .into_iter()
                .map(|(season, episode)| IndexedEpisode {
                    season,
                    number: episode.number,
                    title: episode
                        .title
                        .as_deref()
                        .map(|title| SlotTitle::new(&without_articles(title))),
                })
                .collect(),
        }
    }
}

fn agrees(release: &FileTitle, episode: &SlotTitle) -> bool {
    release.reads_alike(episode) || release.one_letter_from(episode)
}

// Scene names and TMDB differ on articles (`Orpheus.An.Hymn` / `Orpheus, A Hymn`); dropping whole words keeps the apostrophe and `&` folds of the comparison.
fn without_articles(title: &str) -> String {
    title
        .split_whitespace()
        .filter(|word| !ARTICLES.contains(&crate::normalise_for_match(word).as_str()))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::{EpisodeIndex, NamedEpisode};
    use crate::{Episode, Season, SeasonNumbers};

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
    fn every_great_greek_myths_release_names_the_episode_its_title_names() {
        let index = index_of(&GREAT_GREEK_MYTHS);
        let roku: [(u16, &str, NamedEpisode); 20] = [
            (1, "Zeus and the Conquest of Power", NamedEpisode::Numbered),
            (2, "Zeus in Love", NamedEpisode::Numbered),
            (3, "Hades A Reluctant King", titled(1, 4)),
            (4, "Orpheus A Hymn of Impossible Love", titled(1, 13)),
            (5, "Theseus The Ravages of Oversight", titled(1, 16)),
            (6, "Prometheus The Rebel of Olympus", titled(1, 3)),
            (7, "Apollo Shadow and Light", titled(1, 6)),
            (
                8,
                "Dionysus An Outsider in the City",
                NamedEpisode::Numbered,
            ),
            (9, "Dedalus and Icarus A Shattered Dream", titled(1, 17)),
            (10, "Athena Armed Wisdom", titled(1, 5)),
            (11, "Aphrodite Dictated by Desire", titled(1, 7)),
            (12, "Hermes The Impenetrable Messenger", titled(1, 9)),
            (13, "Psyche Beauty and the Beast", titled(1, 11)),
            (
                14,
                "Bellerophon The Man Who Wanted to be a God",
                titled(1, 15),
            ),
            (15, "Perseus The Look of Death", titled(1, 12)),
            (16, "Medea Murderous Love", titled(1, 14)),
            (17, "Heracles The Man Who Became a God", titled(1, 18)),
            (18, "Oedipus The Riddle Solver", titled(1, 19)),
            (19, "Antigone The Woman Who Said No", titled(1, 20)),
            (20, "Tartarus The Damned of the Earth", titled(1, 10)),
        ];
        for (number, title, expected) in roku {
            assert_eq!(
                expected,
                index.episode_named(1, number, title),
                "ROKU S01E{number:02} {title:?} names the cider episode its title names",
            );
        }
    }

    #[test]
    fn mvgroup_season_two_names_season_one_by_its_titles() {
        let index = index_of(&GREAT_GREEK_MYTHS);
        let mvgroup = [
            (1, "Psyche Beauty and the Beast", titled(1, 11)),
            (2, "Perseus The Look of Death", titled(1, 12)),
            (3, "Orpheus An Hymn of Impossible Love", titled(1, 13)),
            (4, "Medea Murderous Love", titled(1, 14)),
            (
                5,
                "Bellerophon The Man Who Wanted to be a God",
                titled(1, 15),
            ),
            (6, "Theseus The Ravages of Oversight", titled(1, 16)),
            (7, "Daedalus and Icarus A Shattered Dream", titled(1, 17)),
        ];
        for (number, title, expected) in mvgroup {
            assert_eq!(
                expected,
                index.episode_named(2, number, title),
                "MVGroup S02E{number:02} {title:?} names the season 1 episode its title names",
            );
        }
    }

    #[test]
    fn a_title_agreeing_with_the_numbered_episode_keeps_the_number() {
        let index = index_of(&[(1, 1, "Part One"), (1, 2, "Part 1 of the Saga")]);
        assert_eq!(
            NamedEpisode::Numbered,
            index.episode_named(1, 1, "Part 1"),
            "`Part 1` agrees with its own episode's `Part One`",
        );
    }

    #[test]
    fn a_number_with_no_indexed_episode_keeps_the_number() {
        let index = index_of(&[(1, 1, "Pilot"), (1, 2, "Homecoming")]);
        assert_eq!(
            NamedEpisode::Numbered,
            index.episode_named(1, 3, "Homecoming"),
            "a numbered episode not yet indexed waits for its row, whatever its title names",
        );
    }

    #[test]
    fn a_title_agreeing_with_no_episode_keeps_the_number() {
        assert_eq!(
            NamedEpisode::Numbered,
            index_of(&GREAT_GREEK_MYTHS).episode_named(1, 3, "Hades Lord of the Dead"),
            "a title no episode's title agrees with names no other episode",
        );
    }

    #[test]
    fn a_title_two_episodes_share_keeps_the_number() {
        let index = index_of(&[(1, 1, "Pilot"), (1, 2, "Homecoming"), (2, 1, "Pilot")]);
        assert_eq!(
            NamedEpisode::Numbered,
            index.episode_named(1, 2, "Pilot"),
            "a title agreeing with two other episodes is ambiguous",
        );
    }

    #[test]
    fn a_release_numbered_as_a_special_keeps_the_number() {
        assert_eq!(
            NamedEpisode::Numbered,
            specials_index().episode_named(0, 25, "The Red Angel"),
            "a release numbered season 0 is never moved by its title",
        );
    }

    #[test]
    fn a_title_never_names_a_special() {
        assert_eq!(
            NamedEpisode::Numbered,
            specials_index().episode_named(2, 11, "Being Michael Burnham"),
            "a title agreeing only with a special names no other episode",
        );
    }

    #[test]
    fn an_untitled_numbered_episode_keeps_the_number() {
        let index = index_of_rows(&[(1, 1, None), (1, 2, Some("Homecoming"))]);
        assert_eq!(
            NamedEpisode::Numbered,
            index.episode_named(1, 1, "Homecoming"),
            "a numbered episode with no title gives the title nothing to disagree with",
        );
    }

    #[test]
    fn a_title_with_no_comparable_text_keeps_the_number() {
        let index = index_of(&[(1, 1, "Pilot"), (1, 2, "The")]);
        assert_eq!(
            NamedEpisode::Numbered,
            index.episode_named(1, 1, "The"),
            "a title of only an article reads no title",
        );
    }

    #[test]
    fn a_near_miss_title_names_no_episode() {
        assert_eq!(
            NamedEpisode::Numbered,
            index_of(&GREAT_GREEK_MYTHS).episode_named(3, 4, "The Man Who Became the God"),
            "two words off agrees with no episode",
        );
    }

    #[test]
    fn residual_a_generic_scene_title_agreeing_with_one_other_episode_moves() {
        // Accepted trade: TMDB titles S01E01 "Pilot, Part One" while the scene
        // name reads "Part 1", which agrees with S01E02 alone.
        let index = index_of(&[(1, 1, "Pilot, Part One"), (1, 2, "Part 1")]);
        assert_eq!(titled(1, 2), index.episode_named(1, 1, "Part One"));
    }

    #[test]
    fn a_series_index_numbers_each_episode_by_its_season_and_leaves_out_an_unlisted_one() {
        let rows = [
            (10, 1, "Pilot"),
            (10, 2, "Homecoming"),
            (20, 1, "Departure"),
            (30, 1, "The Lost Episode"),
        ];
        let episodes: Vec<Episode> = rows
            .iter()
            .map(|&(season_id, number, title)| episode(season_id, number, Some(title)))
            .collect();
        let numbers: SeasonNumbers = [(10, 1), (20, 2)]
            .into_iter()
            .map(|(id, number)| Season {
                id,
                series_id: 1,
                number,
                monitored: true,
            })
            .collect();
        let index = EpisodeIndex::of_series(&numbers, &episodes);

        assert_eq!(titled(2, 1), index.episode_named(1, 1, "Departure"));
        assert_eq!(
            NamedEpisode::Numbered,
            index.episode_named(1, 1, "The Lost Episode"),
            "an episode of a season the map does not list is no target",
        );
    }

    fn specials_index() -> EpisodeIndex {
        index_of(&[
            (0, 19, "The Red Angel"),
            (0, 25, "Being Michael Burnham"),
            (2, 10, "The Red Angel"),
            (2, 11, "Perpetual Infinity"),
        ])
    }

    const fn titled(season: u16, number: u16) -> NamedEpisode {
        NamedEpisode::Titled { season, number }
    }

    fn index_of(rows: &[(u16, u16, &str)]) -> EpisodeIndex {
        index_of_rows(
            &rows
                .iter()
                .map(|&(season, number, title)| (season, number, Some(title)))
                .collect::<Vec<_>>(),
        )
    }

    fn index_of_rows(rows: &[(u16, u16, Option<&str>)]) -> EpisodeIndex {
        let episodes: Vec<(u16, Episode)> = rows
            .iter()
            .map(|&(season, number, title)| (season, episode(i64::from(season), number, title)))
            .collect();
        episodes
            .iter()
            .map(|(season, episode)| (*season, episode))
            .collect()
    }

    fn episode(season_id: i64, number: u16, title: Option<&str>) -> Episode {
        Episode {
            id: 0,
            series_id: 0,
            season_id,
            number,
            absolute_number: None,
            title: title.map(str::to_owned),
            aired_at: None,
            monitored: true,
        }
    }
}
