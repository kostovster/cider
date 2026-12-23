#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use crate::error::StorageError;

use super::{
    SAMPLE_TITLE_CHARS, SearchCycle, SearchEnd, SearchOutcomeReason, SourceNames,
    TargetSearchOutcome,
};

// The `detail` column's CHECK bound, in characters.
const DETAIL_CHARS: usize = 2048;

fn round_trip_end(end: &SearchEnd) -> SearchEnd {
    let detail = end.encode_detail().expect("the detail encodes");
    SearchEnd::decode(end.outcome().reason().as_str(), detail.as_deref())
        .expect("the stored outcome decodes")
}

fn round_trip(outcome: &TargetSearchOutcome) -> TargetSearchOutcome {
    round_trip_end(&SearchEnd::new(outcome.clone(), SourceNames::default()))
        .outcome()
        .clone()
}

#[test]
fn every_outcome_reads_back_as_it_was_stored() {
    let outcomes = vec![
        TargetSearchOutcome::Grabbed {
            candidates: 3,
            release_title: "Animals 1977 FLAC".to_owned(),
        },
        TargetSearchOutcome::NoResults,
        TargetSearchOutcome::AllIdentityRejected {
            candidates: 2,
            sample_titles: vec!["Animals Live".to_owned(), "Wish You Were Here".to_owned()],
        },
        TargetSearchOutcome::Unconfirmed { candidates: 7 },
        TargetSearchOutcome::AllRefused { candidates: 8 },
        TargetSearchOutcome::AllBlocklisted { candidates: 4 },
        TargetSearchOutcome::AllJudged { candidates: 1 },
        TargetSearchOutcome::NoCapableClient { candidates: 2 },
        TargetSearchOutcome::AvailabilityBlocked,
        TargetSearchOutcome::SourcesUnavailable {
            sources: SourceNames::new(["The Pirate Bay", "slskd"]),
        },
        TargetSearchOutcome::SearchError,
        TargetSearchOutcome::GrabError {
            candidates: 5,
            release_title: "Animals 1977 MP3".to_owned(),
        },
        TargetSearchOutcome::UnwantedMidSearch {
            candidates: 6,
            release_title: "Animals 2018 Remix".to_owned(),
        },
        TargetSearchOutcome::Unreached,
    ];

    let read_back: Vec<TargetSearchOutcome> = outcomes.iter().map(round_trip).collect();

    assert_eq!(
        outcomes, read_back,
        "every outcome survives storage unchanged"
    );
}

#[test]
fn a_stored_outcome_keeps_five_clean_bounded_titles() {
    let hostile = format!("\u{202e}Evil\n\u{1b}[31m{}", "\"".repeat(400));
    let outcome = TargetSearchOutcome::AllIdentityRejected {
        candidates: 9,
        sample_titles: vec![hostile; 9],
    };

    let detail = SearchEnd::new(outcome, SourceNames::default())
        .encode_detail()
        .expect("the detail encodes")
        .expect("the outcome carries a detail");
    let read_back = SearchEnd::decode("all_identity_rejected", Some(&detail))
        .expect("the stored outcome decodes")
        .outcome()
        .clone();

    let expected_title = format!("Evil[31m{}…", "\"".repeat(SAMPLE_TITLE_CHARS - 8));
    assert_eq!(
        TargetSearchOutcome::AllIdentityRejected {
            candidates: 9,
            sample_titles: vec![expected_title; 5],
        },
        read_back,
        "five titles are kept, without control or bidi characters, cut and marked",
    );
    assert!(
        detail.chars().count() <= DETAIL_CHARS,
        "the worst-case detail fits the column's CHECK: {} characters",
        detail.chars().count(),
    );
}

#[test]
fn a_stored_title_loses_its_hidden_format_characters() {
    let hidden = "\u{ad}Du\u{180e}ne\u{2060}\u{2064} \u{e0001}\u{e0041}\u{e007f}Part Two";
    let outcome = TargetSearchOutcome::Grabbed {
        candidates: 1,
        release_title: hidden.to_owned(),
    };

    assert_eq!(
        TargetSearchOutcome::Grabbed {
            candidates: 1,
            release_title: "Dune Part Two".to_owned(),
        },
        round_trip(&outcome),
        "the soft hyphen, the Mongolian vowel separator, the word joiner, the invisible operators and the tag characters are dropped",
    );
}

#[test]
fn a_stored_title_loses_its_fillers_and_annotation_characters() {
    let hidden =
        "\u{3164}Du\u{034f}ne\u{115f}\u{1160}\u{ffa0} \u{fff9}\u{fffb}\u{1d173}\u{1d17a}Part Two";
    let outcome = TargetSearchOutcome::Grabbed {
        candidates: 1,
        release_title: hidden.to_owned(),
    };

    assert_eq!(
        TargetSearchOutcome::Grabbed {
            candidates: 1,
            release_title: "Dune Part Two".to_owned(),
        },
        round_trip(&outcome),
        "the Hangul fillers, the combining grapheme joiner, the interlinear annotation and the musical formatting characters are dropped",
    );
}

#[test]
fn a_stored_title_loses_every_other_format_character() {
    let hidden = "\u{600}\u{605}Du\u{6dd}\u{70f}\u{890}\u{891}\u{8e2}ne\u{206a}\u{206f} \u{110bd}\u{110cd}\u{13430}\u{1343f}\u{1bca0}\u{1bca3}Part Two";
    let outcome = TargetSearchOutcome::Grabbed {
        candidates: 1,
        release_title: hidden.to_owned(),
    };

    assert_eq!(
        TargetSearchOutcome::Grabbed {
            candidates: 1,
            release_title: "Dune Part Two".to_owned(),
        },
        round_trip(&outcome),
        "the Arabic, Syriac, Kaithi, Egyptian hieroglyph, shorthand and deprecated format controls are dropped",
    );
}

#[test]
fn a_short_title_is_kept_whole_and_unmarked() {
    let outcome = TargetSearchOutcome::Grabbed {
        candidates: 1,
        release_title: "x".repeat(SAMPLE_TITLE_CHARS),
    };

    assert_eq!(
        outcome,
        round_trip(&outcome),
        "a title at the limit is not cut"
    );
}

#[test]
fn a_detail_without_a_field_its_reason_needs_is_malformed() {
    let decoded = SearchEnd::decode("grabbed", Some(r#"{"candidates":2}"#));

    assert!(
        matches!(decoded, Err(StorageError::MalformedData(_))),
        "a grabbed outcome without its release title is refused: {decoded:?}",
    );
}

#[test]
fn an_unknown_reason_code_is_malformed() {
    assert!(
        matches!(
            SearchOutcomeReason::parse("teleported"),
            Err(StorageError::MalformedData(_))
        ),
        "a code no reason has is refused",
    );
}

#[test]
fn only_an_answered_search_that_left_nothing_to_grab_found_nothing() {
    let found_nothing = [
        TargetSearchOutcome::NoResults,
        TargetSearchOutcome::AllIdentityRejected {
            candidates: 1,
            sample_titles: Vec::new(),
        },
        TargetSearchOutcome::Unconfirmed { candidates: 1 },
        TargetSearchOutcome::AllRefused { candidates: 1 },
        TargetSearchOutcome::AllBlocklisted { candidates: 1 },
        TargetSearchOutcome::AllJudged { candidates: 1 },
    ];
    let found_something_or_failed = [
        TargetSearchOutcome::Grabbed {
            candidates: 1,
            release_title: "Show S01".to_owned(),
        },
        TargetSearchOutcome::NoCapableClient { candidates: 1 },
        TargetSearchOutcome::AvailabilityBlocked,
        TargetSearchOutcome::SourcesUnavailable {
            sources: SourceNames::new(["The Pirate Bay"]),
        },
        TargetSearchOutcome::SearchError,
        TargetSearchOutcome::GrabError {
            candidates: 1,
            release_title: "Show S01".to_owned(),
        },
        TargetSearchOutcome::UnwantedMidSearch {
            candidates: 1,
            release_title: "Show S01".to_owned(),
        },
        TargetSearchOutcome::Unreached,
    ];
    assert_eq!(
        (vec![true; 6], vec![false; 8]),
        (
            found_nothing
                .iter()
                .map(TargetSearchOutcome::found_nothing)
                .collect::<Vec<_>>(),
            found_something_or_failed
                .iter()
                .map(TargetSearchOutcome::found_nothing)
                .collect::<Vec<_>>(),
        ),
        "an answered search that left nothing to grab found nothing; a grab, an error, \
             a gate, a search no source answered or an unreached search did not",
    );
}

#[test]
fn only_a_search_that_found_nothing_keeps_the_sources_it_missed() {
    let missed = SourceNames::new(["The Pirate Bay"]);
    let empty = SearchEnd::new(TargetSearchOutcome::NoResults, missed.clone());
    let grabbed = SearchEnd::new(
        TargetSearchOutcome::Grabbed {
            candidates: 1,
            release_title: "Animals 1977 FLAC".to_owned(),
        },
        missed.clone(),
    );

    assert_eq!(
        (missed, SourceNames::default(), empty.clone()),
        (
            empty.missed().clone(),
            grabbed.missed().clone(),
            round_trip_end(&empty)
        ),
        "a found-nothing search keeps and stores its missed sources; a grab keeps none",
    );
}

#[test]
fn a_search_weighs_on_its_items_empty_count_by_what_it_missed() {
    let missed = SourceNames::new(["The Pirate Bay"]);
    let cycles = [
        SearchEnd::new(TargetSearchOutcome::NoResults, SourceNames::default()),
        SearchEnd::new(TargetSearchOutcome::AllRefused { candidates: 2 }, missed),
        SearchEnd::new(
            TargetSearchOutcome::SourcesUnavailable {
                sources: SourceNames::new(["The Pirate Bay"]),
            },
            SourceNames::default(),
        ),
        SearchEnd::new(TargetSearchOutcome::SearchError, SourceNames::default()),
    ]
    .map(|end| end.cycle());

    assert_eq!(
        [
            Some(SearchCycle::Empty),
            Some(SearchCycle::EmptyMissingSources),
            Some(SearchCycle::SourcesUnavailable),
            None,
        ],
        cycles,
        "an empty search counts, one that missed sources waits for a run, one no source \
             answered counts nothing, an error weighs nothing",
    );
    assert_eq!(
        (
            SearchCycle::Empty,
            SearchCycle::EmptyMissingSources,
            SearchCycle::SourcesUnavailable
        ),
        (
            SearchCycle::Empty.and(SearchCycle::Empty),
            SearchCycle::Empty.and(SearchCycle::EmptyMissingSources),
            SearchCycle::EmptyMissingSources.and(SearchCycle::SourcesUnavailable),
        ),
        "a pass is empty only when every search was, and missed sources when one did",
    );
}

#[test]
fn missed_sources_are_kept_distinct_bounded_and_at_most_five() {
    let names = SourceNames::new([
        "The Pirate Bay",
        "The Pirate Bay",
        "\u{202e}slskd",
        "a",
        "b",
        "c",
        "d",
    ]);

    assert_eq!(
        vec!["The Pirate Bay", "slskd", "a", "b", "c"],
        names.names(),
        "a repeated name is kept once, a hidden character dropped, and five kept",
    );
}
