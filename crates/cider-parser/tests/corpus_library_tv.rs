// allow-reason: integration-test harness — failing to read a corpus file should crash the test loudly.
#![allow(clippy::panic)]

// Sibling of the release-name corpus (`tests/corpus/tv/`), not a subtree, so the release-name snapshot glob never picks these up.

use cider_core::MediaType;
use cider_parser::parse_library_name;

#[macro_use]
mod common;

corpus_snapshots!(
    tv_library_corpus_snapshots,
    "corpus/library/tv/**/*.txt",
    |input| {
        let segments: Vec<&str> = input.split('/').collect();
        parse_library_name(&segments, MediaType::Tv)
    }
);
