//! The episode a TV file or release name numbers, and the episode title it
//! writes after that number.

use cider_core::{EpisodeIndex, NamedEpisode};

use crate::{EpisodeNumbers, MAX_INPUT_LEN, normalise, season_episode, title_trim, year};

/// The episodes a TV name numbers and, for a name numbering one episode, the
/// episode title written after its number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EpisodeName(Reading);

#[derive(Debug, Clone, PartialEq, Eq)]
enum Reading {
    Titled {
        season: u16,
        number: u16,
        title: String,
    },
    Numbered(EpisodeNumbers),
}

/// The episode reading of a TV `stem`; `None` when it names no episode or is
/// longer than a name the parser reads.
///
/// Its title is the word run between the season/episode marker and the year or
/// first resolution or source tag after it, edge separators trimmed; a
/// multi-episode name, an empty run or no tag after the marker reads none.
#[must_use]
pub fn episode_name_of(stem: &str) -> Option<EpisodeName> {
    let tokens = if stem.len() <= MAX_INPUT_LEN {
        normalise::tokenise(stem)
    } else {
        Vec::new()
    };
    season_episode::first_marker(&tokens).and_then(|found| {
        let season = found.marker.season.unwrap_or_default();
        match (
            found.marker.episodes.as_slice(),
            title_after(&tokens, found.end),
        ) {
            (&[number], Some(title)) => Some(Reading::Titled {
                season,
                number,
                title,
            }),
            _ => EpisodeNumbers::new(season, found.marker.episodes).map(Reading::Numbered),
        }
        .map(EpisodeName)
    })
}

impl EpisodeName {
    /// The episode title the name writes, if it reads one.
    #[must_use]
    pub fn title(&self) -> Option<&str> {
        match &self.0 {
            Reading::Titled { title, .. } => Some(title),
            Reading::Numbered(_) => None,
        }
    }

    /// How many episodes the name numbers; never 0.
    #[must_use]
    pub fn episode_count(&self) -> usize {
        match &self.0 {
            Reading::Titled { .. } => 1,
            Reading::Numbered(numbers) => numbers.episodes().len(),
        }
    }

    /// This name, taking `download`'s title when it reads none itself and both
    /// number the same season and episodes.
    #[must_use]
    pub fn titled_by(self, download: &Self) -> Self {
        match (&self.0, &download.0) {
            (Reading::Numbered(numbers), Reading::Titled { season, number, .. })
                if *numbers == EpisodeNumbers::one(*season, *number) =>
            {
                download.clone()
            }
            _ => self,
        }
    }

    /// The episodes this name is, judged against the series' `index`: the
    /// other episode its title names when the index takes it for that one,
    /// else the episodes it numbers.
    #[must_use]
    pub fn episodes_in(&self, index: &EpisodeIndex) -> EpisodeNumbers {
        match &self.0 {
            Reading::Titled {
                season,
                number,
                title,
            } => match index.episode_named(*season, *number, title) {
                NamedEpisode::Titled { season, number } => EpisodeNumbers::one(season, number),
                NamedEpisode::Numbered => EpisodeNumbers::one(*season, *number),
            },
            Reading::Numbered(numbers) => numbers.clone(),
        }
    }
}

fn title_after(tokens: &[String], marker_end: usize) -> Option<String> {
    debug_assert!(
        marker_end <= tokens.len(),
        "a marker ends inside its token run"
    );
    let after = &tokens[marker_end..];
    title_trim::tag_onset(after, year::extract(tokens))
        .map(|onset| {
            let run = &after[..onset];
            let first = run
                .iter()
                .position(|word| !title_trim::is_separator_token(word))
                .unwrap_or(run.len());
            let last = run
                .iter()
                .rposition(|word| !title_trim::is_separator_token(word))
                .map_or(first, |at| at + 1);
            run[first..last].join(" ")
        })
        .filter(|title| !title.is_empty())
}
