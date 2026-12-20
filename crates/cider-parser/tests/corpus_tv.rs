// allow-reason: integration-test harness — failing to read a corpus file should crash the test loudly.
#![allow(clippy::panic)]

use std::fs;

use cider_core::{Episode, EpisodeIndex};
use cider_parser::{episode_name_of, parse};

#[macro_use]
mod common;

corpus_snapshots!(tv_corpus_snapshots, "corpus/tv/**/*.txt", |input| {
    parse(input)
});

#[test]
fn tv_corpus_episode_names_number_what_parse_numbers() {
    insta::glob!("corpus/tv/**/*.txt", |path| {
        let input =
            fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        let input = input.trim_end_matches('\n');
        assert_eq!(
            parse(input).episode_numbers(),
            episode_name_of(input).map(|name| name.episodes_in(&unindexed())),
            "{input} numbers the same episodes in its episode reading",
        );
    });
}

fn unindexed() -> EpisodeIndex {
    std::iter::empty::<(u16, &Episode)>().collect()
}
