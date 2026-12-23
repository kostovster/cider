#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
use cider_common::rfc3339;

use cider_core::{LibraryState, MediaType, QualityTier, SearchCadence, SearchedItem, Sought};
use cider_storage::ConsecutiveFailures;
use cider_storage::test_util::{self, at};
use jiff::{SignedDuration, Timestamp};

use super::{
    AcquisitionFacts, AcquisitionGate, AcquisitionRecords, AcquisitionStatusView,
    AcquisitionVerdict, ReleaseGateView, SearchTierView,
};

const HOUR: i64 = 3_600;

fn rfc(secs: i64) -> String {
    rfc3339::print(at(secs))
}

// A monitored, file-less item the loop wants, searched at hour 10 with a four-hour re-search interval and no failures.
fn wanted() -> AcquisitionFacts {
    AcquisitionFacts {
        monitored: true,
        state: LibraryState::Missing,
        upcoming: Vec::new(),
        open_grab: false,
        in_flight: false,
        better_copy: None,
        optional_missing: 0,
        failures: ConsecutiveFailures::none(),
        searched: SearchedItem {
            last_search_at: Some(at(10 * HOUR)),
            sought: Sought::Missing { since: at(0) },
            owes_retry: false,
        },
        scope_last_search_at: Some(at(10 * HOUR)),
        cadence: SearchCadence::new(SignedDuration::from_hours(4)),
    }
}

fn assemble(facts: &AcquisitionFacts, now: Timestamp) -> AcquisitionStatusView {
    AcquisitionStatusView::assemble(facts, AcquisitionRecords::default(), None, now)
}

fn status(
    verdict: AcquisitionVerdict,
    gates: Vec<AcquisitionGate>,
    last_search_at: Option<String>,
    next_search_at: Option<String>,
) -> AcquisitionStatusView {
    AcquisitionStatusView {
        verdict,
        gates,
        search_tier: next_search_at.as_ref().map(|_next| SearchTierView::Regular),
        last_search_at,
        next_search_at,
        recent_failures: Vec::new(),
        failures_total: 0,
        blocklisted: Vec::new(),
        blocklisted_total: 0,
        judged: Vec::new(),
        judged_total: 0,
        skipped_sources: Vec::new(),
        season: None,
        last_outcome: None,
    }
}

#[test]
fn a_wanted_item_is_searched_at_its_scopes_next_recheck() {
    assert_eq!(
        status(
            AcquisitionVerdict::Searching,
            Vec::new(),
            Some(rfc(10 * HOUR)),
            Some(rfc(14 * HOUR)),
        ),
        assemble(&wanted(), at(11 * HOUR)),
    );
}

#[test]
fn an_item_missing_for_thirty_days_is_tried_a_day_after_its_last_search() {
    let day = 24 * HOUR;
    let facts = AcquisitionFacts {
        searched: SearchedItem {
            last_search_at: Some(at(40 * day)),
            sought: Sought::Missing { since: at(0) },
            owes_retry: false,
        },
        scope_last_search_at: Some(at(40 * day + HOUR)),
        ..wanted()
    };
    let mut expected = status(
        AcquisitionVerdict::Searching,
        Vec::new(),
        Some(rfc(40 * day)),
        Some(rfc(41 * day)),
    );
    expected.search_tier = Some(SearchTierView::Daily);
    assert_eq!(
        expected,
        assemble(&facts, at(40 * day + 2 * HOUR)),
        "its own last search decides, a day on, not its scope's next visit",
    );
}

#[test]
fn an_item_owed_a_retry_is_tried_now_unless_it_backs_off() {
    let owed = AcquisitionFacts {
        searched: SearchedItem {
            owes_retry: true,
            ..wanted().searched
        },
        ..wanted()
    };
    let backed_off = AcquisitionFacts {
        failures: ConsecutiveFailures::since(1, at(11 * HOUR)),
        ..owed.clone()
    };
    assert_eq!(
        [11 * HOUR, 15 * HOUR].map(|next| Some(rfc(next))),
        [owed, backed_off].map(|facts| assemble(&facts, at(11 * HOUR)).next_search_at),
    );
}

#[test]
fn a_scope_visit_past_the_last_instant_puts_the_next_search_there() {
    let facts = AcquisitionFacts {
        searched: SearchedItem {
            last_search_at: None,
            sought: Sought::Missing { since: at(0) },
            owes_retry: false,
        },
        cadence: SearchCadence::new(SignedDuration::from_secs(i64::MAX)),
        ..wanted()
    };
    assert_eq!(
        status(
            AcquisitionVerdict::Searching,
            Vec::new(),
            None,
            Some(rfc3339::print(Timestamp::MAX)),
        ),
        assemble(&facts, at(11 * HOUR)),
    );
}

#[test]
fn an_item_never_searched_waits_for_its_scopes_next_visit() {
    let facts = AcquisitionFacts {
        searched: SearchedItem {
            last_search_at: None,
            sought: Sought::Missing { since: at(0) },
            owes_retry: false,
        },
        ..wanted()
    };
    assert_eq!(
        status(
            AcquisitionVerdict::Searching,
            Vec::new(),
            None,
            Some(rfc(14 * HOUR)),
        ),
        assemble(&facts, at(11 * HOUR)),
    );
}

#[test]
fn a_never_searched_wanted_item_is_due_now() {
    let facts = AcquisitionFacts {
        searched: SearchedItem {
            last_search_at: None,
            sought: Sought::Missing { since: at(0) },
            owes_retry: false,
        },
        scope_last_search_at: None,
        ..wanted()
    };
    assert_eq!(
        status(
            AcquisitionVerdict::Searching,
            Vec::new(),
            None,
            Some(rfc(11 * HOUR))
        ),
        assemble(&facts, at(11 * HOUR)),
    );
}

#[test]
fn the_status_prints_its_instants_as_rfc3339_with_a_utc_offset() {
    let facts = AcquisitionFacts {
        failures: ConsecutiveFailures::since(2, at(12 * HOUR)),
        ..wanted()
    };
    assert_eq!(
        status(
            AcquisitionVerdict::Waiting,
            vec![AcquisitionGate::FailureBackoff {
                consecutive_failures: 2,
                last_failed_at: "1970-01-01T12:00:00+00:00".to_owned(),
                until: "1970-01-01T20:00:00+00:00".to_owned(),
            }],
            Some("1970-01-01T10:00:00+00:00".to_owned()),
            Some("1970-01-01T20:00:00+00:00".to_owned()),
        ),
        assemble(&facts, at(13 * HOUR)),
    );
}

#[test]
fn a_cleared_backoff_is_no_gate_and_the_recheck_decides() {
    let facts = AcquisitionFacts {
        failures: ConsecutiveFailures::since(1, at(HOUR)),
        ..wanted()
    };
    assert_eq!(
        status(
            AcquisitionVerdict::Searching,
            Vec::new(),
            Some(rfc(10 * HOUR)),
            Some(rfc(14 * HOUR)),
        ),
        assemble(&facts, at(11 * HOUR)),
    );
}

#[test]
fn a_release_gate_shows_instead_of_the_last_search() {
    // An availability-blocked movie still has its scope stamped by the loop,
    // but no indexer was asked: the view names the gate and no schedule.
    let facts = AcquisitionFacts {
        state: LibraryState::Upcoming,
        upcoming: vec![AcquisitionGate::WaitingForRelease(ReleaseGateView {
            release: None,
            opens_at: None,
        })],
        ..wanted()
    };
    assert_eq!(
        status(
            AcquisitionVerdict::Waiting,
            vec![AcquisitionGate::WaitingForRelease(ReleaseGateView {
                release: None,
                opens_at: None,
            })],
            None,
            None,
        ),
        assemble(&facts, at(11 * HOUR)),
    );
}

#[test]
fn an_upcoming_item_in_backoff_lists_both_gates() {
    let not_aired = AcquisitionGate::NotAired {
        aired_at: rfc3339::print(at(30 * HOUR)),
    };
    let facts = AcquisitionFacts {
        state: LibraryState::Upcoming,
        upcoming: vec![not_aired.clone()],
        failures: ConsecutiveFailures::since(1, at(10 * HOUR)),
        ..wanted()
    };
    let view = assemble(&facts, at(11 * HOUR));
    assert_eq!(AcquisitionVerdict::Waiting, view.verdict);
    assert_eq!(
        vec![
            not_aired,
            AcquisitionGate::FailureBackoff {
                consecutive_failures: 1,
                last_failed_at: rfc3339::print(at(10 * HOUR)),
                until: rfc3339::print(at(14 * HOUR)),
            },
        ],
        view.gates,
    );
}

#[test]
fn an_open_grab_in_flight_reads_downloading() {
    let facts = AcquisitionFacts {
        state: LibraryState::Downloading,
        open_grab: true,
        in_flight: true,
        ..wanted()
    };
    assert_eq!(
        status(
            AcquisitionVerdict::Waiting,
            vec![AcquisitionGate::Downloading],
            None,
            None,
        ),
        assemble(&facts, at(11 * HOUR)),
    );
}

#[test]
fn an_open_grab_not_in_flight_reads_open_grab() {
    let facts = AcquisitionFacts {
        state: LibraryState::Downloading,
        open_grab: true,
        in_flight: false,
        failures: ConsecutiveFailures::since(1, at(10 * HOUR)),
        ..wanted()
    };
    assert_eq!(
        status(
            AcquisitionVerdict::Waiting,
            vec![AcquisitionGate::OpenGrab],
            None,
            None,
        ),
        assemble(&facts, at(11 * HOUR)),
        "an open grab is the gate; an older failure streak does not add one",
    );
}

#[test]
fn a_complete_album_missing_only_optional_tracks_notes_them() {
    let facts = AcquisitionFacts {
        state: LibraryState::Available,
        optional_missing: 2,
        ..wanted()
    };
    assert_eq!(
        status(
            AcquisitionVerdict::Complete,
            vec![AcquisitionGate::OnlyOptionalMissing { optional_tracks: 2 }],
            None,
            None,
        ),
        assemble(&facts, at(11 * HOUR)),
    );
}

#[test]
fn a_complete_item_has_no_gate() {
    let facts = AcquisitionFacts {
        state: LibraryState::Available,
        ..wanted()
    };
    assert_eq!(
        status(AcquisitionVerdict::Complete, Vec::new(), None, None),
        assemble(&facts, at(11 * HOUR)),
    );
}

// A monitored item holding a Blu-ray 1080p file under a profile that upgrades to 4K, sought for a better copy and last searched at hour 10.
fn upgrading() -> AcquisitionFacts {
    let profile = test_util::quality_profile(
        "4K",
        MediaType::Movies,
        &[QualityTier::WebDl2160p, QualityTier::BluRay1080p],
        QualityTier::WebDl2160p,
    );
    AcquisitionFacts {
        state: LibraryState::Available,
        better_copy: profile.better_copy(QualityTier::BluRay1080p).ok(),
        searched: SearchedItem {
            last_search_at: Some(at(10 * HOUR)),
            sought: Sought::BetterCopy,
            owes_retry: false,
        },
        ..wanted()
    }
}

#[test]
fn an_item_sought_for_a_better_copy_is_upgrading_once_a_day() {
    let mut expected = status(
        AcquisitionVerdict::Upgrading,
        Vec::new(),
        Some(rfc(10 * HOUR)),
        Some(rfc(34 * HOUR)),
    );
    expected.search_tier = Some(SearchTierView::Daily);
    assert_eq!(
        (expected, true),
        (
            assemble(&upgrading(), at(11 * HOUR)),
            upgrading().seeks_better_copy()
        ),
    );
}

#[test]
fn an_item_whose_better_copy_downloads_waits_on_its_grab() {
    let downloading = AcquisitionFacts {
        open_grab: true,
        in_flight: true,
        ..upgrading()
    };
    let finished = AcquisitionFacts {
        in_flight: false,
        ..downloading.clone()
    };
    assert_eq!(
        [
            (
                status(
                    AcquisitionVerdict::Waiting,
                    vec![AcquisitionGate::Downloading],
                    None,
                    None
                ),
                true
            ),
            (
                status(
                    AcquisitionVerdict::Waiting,
                    vec![AcquisitionGate::OpenGrab],
                    None,
                    None
                ),
                true
            ),
        ],
        [downloading, finished]
            .map(|facts| (assemble(&facts, at(11 * HOUR)), facts.seeks_better_copy())),
        "the search waits on the grab and still seeks the better copy",
    );
}

#[test]
fn an_upgrading_item_in_backoff_waits_for_it() {
    let facts = AcquisitionFacts {
        failures: ConsecutiveFailures::since(1, at(12 * HOUR)),
        ..upgrading()
    };
    let mut expected = status(
        AcquisitionVerdict::Waiting,
        vec![AcquisitionGate::FailureBackoff {
            consecutive_failures: 1,
            last_failed_at: rfc(12 * HOUR),
            until: rfc(16 * HOUR),
        }],
        Some(rfc(10 * HOUR)),
        Some(rfc(34 * HOUR)),
    );
    expected.search_tier = Some(SearchTierView::Daily);
    assert_eq!(expected, assemble(&facts, at(13 * HOUR)));
}

#[test]
fn a_held_item_its_release_gate_holds_waits_on_it_and_seeks_nothing() {
    let gate = AcquisitionGate::WaitingForRelease(ReleaseGateView {
        release: None,
        opens_at: None,
    });
    let facts = AcquisitionFacts {
        upcoming: vec![gate.clone()],
        failures: ConsecutiveFailures::since(1, at(10 * HOUR)),
        ..upgrading()
    };
    assert_eq!(
        (
            status(
                AcquisitionVerdict::Waiting,
                vec![
                    gate,
                    AcquisitionGate::FailureBackoff {
                        consecutive_failures: 1,
                        last_failed_at: rfc(10 * HOUR),
                        until: rfc(14 * HOUR),
                    },
                ],
                None,
                None,
            ),
            false,
        ),
        (assemble(&facts, at(11 * HOUR)), facts.seeks_better_copy()),
    );
}

#[test]
fn an_item_its_profile_takes_no_better_copy_of_is_complete() {
    let facts = AcquisitionFacts {
        better_copy: None,
        open_grab: true,
        in_flight: true,
        ..upgrading()
    };
    assert_eq!(
        (
            status(AcquisitionVerdict::Complete, Vec::new(), None, None),
            false
        ),
        (assemble(&facts, at(11 * HOUR)), facts.seeks_better_copy()),
        "a grab of a copy the search does not seek holds nothing back",
    );
}

#[test]
fn an_unmonitored_item_seeks_no_better_copy() {
    let facts = AcquisitionFacts {
        monitored: false,
        ..upgrading()
    };
    assert_eq!(
        (
            status(AcquisitionVerdict::NotMonitored, Vec::new(), None, None),
            false
        ),
        (assemble(&facts, at(11 * HOUR)), facts.seeks_better_copy()),
    );
}

#[test]
fn an_unmonitored_item_is_not_wanted_whatever_its_state() {
    let facts = AcquisitionFacts {
        monitored: false,
        failures: ConsecutiveFailures::since(1, at(10 * HOUR)),
        ..wanted()
    };
    assert_eq!(
        status(AcquisitionVerdict::NotMonitored, Vec::new(), None, None),
        assemble(&facts, at(11 * HOUR)),
    );
}
