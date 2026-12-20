// allow-reason: integration-test harness — failing to read a corpus file should crash the test loudly.
#![allow(clippy::panic)]

use cider_parser::parse;

#[macro_use]
mod common;

corpus_snapshots!(movies_corpus_snapshots, "corpus/movies/**/*.txt", |input| {
    parse(input)
});
