// allow-reason: integration-test harness — failing to read a corpus file should crash the test loudly.
#![allow(clippy::panic)]

// This corpus is a sibling of the release-name corpus (`tests/corpus/movies/`), not a subtree of it, so the release-name snapshot glob never picks these up.

use cider_core::MediaType;
use cider_parser::parse_library_name;

#[macro_use]
mod common;

corpus_snapshots!(
    movies_library_corpus_snapshots,
    "corpus/library/movies/**/*.txt",
    |input| {
        let segments: Vec<&str> = input.split('/').collect();
        parse_library_name(&segments, MediaType::Movies)
    }
);
