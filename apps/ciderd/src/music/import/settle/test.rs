use cider_core::GrabStatus;
use cider_storage::{BlocklistKind, MatcherVersion};

use crate::music::import::test::one_file_refused;

const TABLE_ALBUM: i64 = 7;

fn wanting_album() -> super::AlbumFacts {
    super::AlbumFacts {
        id: TABLE_ALBUM,
        gone: super::Fact::Known(false),
        wants_tracks: super::Fact::Known(true),
    }
}

fn album_wanting(wants_tracks: super::Fact<bool>) -> super::AlbumFacts {
    super::AlbumFacts {
        wants_tracks,
        ..wanting_album()
    }
}

fn partial_batch(
    newest_grab: Option<GrabStatus>,
    remove_failed: super::Fact<bool>,
) -> super::TransferFacts {
    super::TransferFacts {
        failures: one_file_refused(),
        newest_grab,
        remove_failed,
    }
}

fn claimed_pass() -> super::PassFacts {
    super::PassFacts {
        imported: 0,
        already_held: false,
        stuck_reason: super::DrainReason::ZeroProgress,
        target: super::PassTarget::OpenAlbum(wanting_album()),
        transfer: None,
        zero_progress_ticks: 1,
    }
}

fn untargeted_pass() -> super::PassFacts {
    super::PassFacts {
        target: super::PassTarget::Untargeted,
        ..claimed_pass()
    }
}

fn terminal_pass() -> super::PassFacts {
    super::PassFacts {
        target: super::PassTarget::TerminalAlbum(wanting_album()),
        ..claimed_pass()
    }
}

fn assert_settles(rows: &[(&str, super::PassFacts, super::Settle)]) {
    let expected: Vec<(&str, super::Settle)> = rows
        .iter()
        .map(|(row, _, settle)| (*row, *settle))
        .collect();
    let decided: Vec<(&str, super::Settle)> = rows
        .iter()
        .map(|(row, facts, _)| (*row, super::decide(facts)))
        .collect();
    assert_eq!(
        expected, decided,
        "each row of the settle table answers its own settle",
    );
}

#[test]
fn the_settle_table_finalizes_or_retires_a_pass_by_what_it_landed() {
    use super::{Fact, PassFacts, Settle};
    let open = Some(GrabStatus::Grabbed);
    let retire = Settle::RetireTransferFailed(partial_batch(open, Fact::Known(true)));
    assert_settles(&[
        (
            "a pass that landed files",
            PassFacts {
                imported: 2,
                ..claimed_pass()
            },
            Settle::Finalize,
        ),
        (
            "a claimed partial batch that landed files, its album wanting more",
            PassFacts {
                imported: 1,
                transfer: Some(partial_batch(open, Fact::Known(true))),
                ..claimed_pass()
            },
            retire,
        ),
        (
            "a claimed partial batch that landed files, its album wanting no more",
            PassFacts {
                imported: 1,
                transfer: Some(partial_batch(open, Fact::Known(true))),
                target: super::PassTarget::OpenAlbum(album_wanting(Fact::Known(false))),
                ..claimed_pass()
            },
            Settle::Finalize,
        ),
        (
            "a claimed partial batch that landed files, its album unreadable",
            PassFacts {
                imported: 1,
                transfer: Some(partial_batch(open, Fact::Known(true))),
                target: super::PassTarget::OpenAlbum(album_wanting(Fact::Unknown)),
                ..claimed_pass()
            },
            Settle::Defer,
        ),
        (
            "a claimed partial batch that landed nothing",
            PassFacts {
                transfer: Some(partial_batch(open, Fact::Known(true))),
                ..claimed_pass()
            },
            retire,
        ),
        (
            "a claimed partial batch whose files are already held, its album wanting more",
            PassFacts {
                already_held: true,
                transfer: Some(partial_batch(open, Fact::Known(true))),
                ..claimed_pass()
            },
            retire,
        ),
        (
            "a claimed partial batch whose files are already held, its album wanting no more",
            PassFacts {
                already_held: true,
                transfer: Some(partial_batch(open, Fact::Known(true))),
                target: super::PassTarget::OpenAlbum(album_wanting(Fact::Known(false))),
                ..claimed_pass()
            },
            Settle::Finalize,
        ),
        (
            "a claimed partial batch whose files are already held, its album unreadable",
            PassFacts {
                already_held: true,
                transfer: Some(partial_batch(open, Fact::Known(true))),
                target: super::PassTarget::OpenAlbum(album_wanting(Fact::Unknown)),
                ..claimed_pass()
            },
            Settle::Defer,
        ),
        (
            "an untargeted partial batch that landed nothing, its grab open",
            PassFacts {
                transfer: Some(partial_batch(open, Fact::Known(true))),
                ..untargeted_pass()
            },
            retire,
        ),
    ]);
}

#[test]
fn the_settle_table_skips_finalizes_or_removes_a_pass_that_landed_nothing() {
    use super::{AlbumFacts, Fact, PassFacts, Settle};
    let retired = Some(GrabStatus::Failed);
    assert_settles(&[
        (
            "a claimed pass, its album gone",
            PassFacts {
                target: super::PassTarget::OpenAlbum(AlbumFacts {
                    gone: Fact::Known(true),
                    wants_tracks: Fact::Known(false),
                    ..wanting_album()
                }),
                ..claimed_pass()
            },
            Settle::SkipGoneAlbum,
        ),
        (
            "a claimed pass, its album unreadable",
            PassFacts {
                target: super::PassTarget::OpenAlbum(AlbumFacts {
                    gone: Fact::Unknown,
                    wants_tracks: Fact::Unknown,
                    ..wanting_album()
                }),
                ..claimed_pass()
            },
            Settle::Defer,
        ),
        (
            "a claimed pass already held, its album wanting no more",
            PassFacts {
                already_held: true,
                target: super::PassTarget::OpenAlbum(album_wanting(Fact::Known(false))),
                ..claimed_pass()
            },
            Settle::Finalize,
        ),
        (
            "a claimed pass already held, its album's tracks unreadable",
            PassFacts {
                already_held: true,
                target: super::PassTarget::OpenAlbum(album_wanting(Fact::Unknown)),
                ..claimed_pass()
            },
            Settle::Defer,
        ),
        (
            "a partial batch whose grab retired, failed downloads kept",
            PassFacts {
                transfer: Some(partial_batch(retired, Fact::Known(false))),
                ..terminal_pass()
            },
            Settle::LeaveOnClient,
        ),
        (
            "a partial batch whose grab retired, the removal setting unreadable",
            PassFacts {
                transfer: Some(partial_batch(retired, Fact::Unknown)),
                ..terminal_pass()
            },
            Settle::Defer,
        ),
        (
            "a partial batch whose grab retired, failed downloads removed",
            PassFacts {
                transfer: Some(partial_batch(retired, Fact::Known(true))),
                ..terminal_pass()
            },
            Settle::RemoveRetiredBatch,
        ),
    ]);
}

#[test]
fn the_settle_table_counts_a_pass_that_landed_nothing_toward_retirement() {
    use super::{DrainReason, Fact, PassFacts, Settle, ZERO_PROGRESS_RETIRE_TICKS, ZeroImport};
    assert_settles(&[
        (
            "below the ceiling",
            claimed_pass(),
            Settle::ZeroImport(ZeroImport::Count),
        ),
        (
            "at the ceiling",
            PassFacts {
                zero_progress_ticks: ZERO_PROGRESS_RETIRE_TICKS,
                ..claimed_pass()
            },
            Settle::ZeroImport(ZeroImport::RetireStuck {
                reason: DrainReason::ZeroProgress,
                album_id: TABLE_ALBUM,
            }),
        ),
        (
            "its album wanting no more",
            PassFacts {
                target: super::PassTarget::OpenAlbum(album_wanting(Fact::Known(false))),
                ..claimed_pass()
            },
            Settle::ZeroImport(ZeroImport::Reset),
        ),
        (
            "its album's tracks unreadable",
            PassFacts {
                target: super::PassTarget::OpenAlbum(album_wanting(Fact::Unknown)),
                ..claimed_pass()
            },
            Settle::Defer,
        ),
        (
            "no album behind it",
            untargeted_pass(),
            Settle::ZeroImport(ZeroImport::UntargetedBatch),
        ),
    ]);
}

#[test]
fn a_stuck_download_names_the_unmatched_reason_only_when_track_matching_refused_every_file() {
    use cider_import::music::MusicImportOutcome as Outcome;
    let refused = || Outcome::NoTrackMatch {
        source: "/dl/01.flac".to_owned(),
    };
    let conflict = Outcome::Conflict {
        album_id: 1,
        source: "/dl/02.flac".to_owned(),
        destination: "/lib/02.flac".to_owned(),
    };
    assert_eq!(
        super::DrainReason::Unmatched,
        super::DrainReason::for_stuck_download(&[refused(), refused()]),
        "every file refused by track matching",
    );
    let far = Outcome::LengthRefused {
        album_id: 1,
        track_id: 1,
        source: "/dl/03.flac".to_owned(),
        file_ms: 184_200,
        track_ms: 282_485,
    };
    assert_eq!(
        super::DrainReason::LengthRefused,
        super::DrainReason::for_stuck_download(&[refused(), far]),
        "every file refused by track matching, one of them on its length",
    );
    assert_eq!(
        [Some(BlocklistKind::Matcher {
            version: MatcherVersion::new(cider_import::MATCHER_VERSION),
        }); 3],
        [
            super::DrainReason::Unmatched,
            super::DrainReason::LengthRefused,
            super::DrainReason::ZeroProgress
        ]
        .map(super::DrainReason::blocklist_kind),
        "an unmatched, length-refused or nothing-new download blocklists until a newer \
             matcher",
    );
    assert_eq!(
        super::DrainReason::ZeroProgress,
        super::DrainReason::for_stuck_download(&[refused(), conflict]),
        "a conflict beside the refusals",
    );
    let contested = || Outcome::ContestedSlot {
        album_id: 1,
        track_id: 1,
        source: "/dl/MP3/01.flac".to_owned(),
        duration_ms: None,
        held: false,
    };
    assert_eq!(
        super::DrainReason::ZeroProgress,
        super::DrainReason::for_stuck_download(&[contested(), contested()]),
        "every file's claim yielded to a competing copy",
    );
    assert_eq!(
        super::DrainReason::ZeroProgress,
        super::DrainReason::for_stuck_download(&[refused(), contested()]),
        "a yielded claim beside a refusal",
    );
    assert_eq!(
        super::DrainReason::ZeroProgress,
        super::DrainReason::for_stuck_download(&[]),
        "a pass with no outcomes",
    );
    assert_eq!(
        [None; 2],
        [
            super::DrainReason::SourceGone,
            super::DrainReason::UntargetedUnimported {
                remove_failed: super::Fact::Known(true),
            },
        ]
        .map(super::DrainReason::blocklist_kind),
        "the other reasons never blocklist",
    );
}
