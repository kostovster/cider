// allow-reason: integration-test harness — failing to read a corpus file should crash the test loudly.
#![allow(clippy::panic)]

use cider_parser::parse;

#[macro_use]
mod common;

corpus_snapshots!(music_corpus_snapshots, "corpus/music/**/*.txt", |input| {
    parse(input)
});
