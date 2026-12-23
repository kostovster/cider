use cider_core::{FailureReason, GrabStatus};
use cider_download::TransferFailures;
use cider_import::music::MusicImportOutcome;
use cider_storage::{BlocklistKind, MatcherVersion};

// A few minutes of grace at the import poll cadence, enough to ride out a
// transient before concluding the download can never satisfy its album.
pub const ZERO_PROGRESS_RETIRE_TICKS: u32 = 3;

// The settle table: one row per way a pass can settle, in the order the rows
// are tried. A row that needs a fact storage could not read answers `Defer`.
pub fn decide(facts: &PassFacts) -> Settle {
    match facts.transfer_failure() {
        Fact::Unknown => Settle::Defer,
        Fact::Known(retired) => facts
            .landed_or_gone(retired)
            .or_else(|| retired.map(Settle::RetireTransferFailed))
            .or_else(|| facts.already_held_settle())
            .or_else(|| facts.partial_settle())
            .unwrap_or_else(|| facts.zero_import_settle()),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fact<T> {
    Known(T),
    Unknown,
}

impl<T> Fact<T> {
    fn map<U, F>(self, f: F) -> Fact<U>
    where
        F: FnOnce(T) -> U,
    {
        match self {
            Self::Known(value) => Fact::Known(f(value)),
            Self::Unknown => Fact::Unknown,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AlbumFacts {
    pub id: i64,
    pub gone: Fact<bool>,
    pub wants_tracks: Fact<bool>,
}

// The three downloads a pass can settle: one an open album grab claims, one
// whose album grab already ended (walked again to drain it), and one no album
// grab names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PassTarget {
    OpenAlbum(AlbumFacts),
    TerminalAlbum(AlbumFacts),
    Untargeted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransferFacts {
    pub failures: TransferFailures,
    pub newest_grab: Option<GrabStatus>,
    pub remove_failed: Fact<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PassFacts {
    pub imported: usize,
    pub already_held: bool,
    pub stuck_reason: DrainReason,
    pub target: PassTarget,
    pub transfer: Option<TransferFacts>,
    pub zero_progress_ticks: u32,
}

impl PassFacts {
    // A partly transferred batch behind an open album grab retires now unless
    // its files are in the library (landed now, or on a pass that deferred)
    // and its album wants no more; one behind no open album grab retires only
    // when it landed nothing and its grab is still open.
    fn transfer_failure(&self) -> Fact<Option<TransferFacts>> {
        let Some(transfer) = self.transfer else {
            return Fact::Known(None);
        };
        match self.target {
            PassTarget::OpenAlbum(_) if self.imported == 0 && !self.already_held => {
                Fact::Known(Some(transfer))
            }
            PassTarget::OpenAlbum(album) => {
                album.wants_tracks.map(|wants| wants.then_some(transfer))
            }
            PassTarget::TerminalAlbum(_) | PassTarget::Untargeted if self.imported == 0 => {
                Fact::Known((transfer.newest_grab == Some(GrabStatus::Grabbed)).then_some(transfer))
            }
            PassTarget::TerminalAlbum(_) | PassTarget::Untargeted => Fact::Known(None),
        }
    }

    fn landed_or_gone(&self, retired: Option<TransferFacts>) -> Option<Settle> {
        match self.target {
            _ if 0 < self.imported && retired.is_none() => Some(Settle::Finalize),
            PassTarget::OpenAlbum(album) if self.imported == 0 => match album.gone {
                Fact::Known(false) => None,
                Fact::Known(true) => Some(Settle::SkipGoneAlbum),
                Fact::Unknown => Some(Settle::Defer),
            },
            PassTarget::OpenAlbum(_) | PassTarget::TerminalAlbum(_) | PassTarget::Untargeted => {
                None
            }
        }
    }

    // An open grab whose files the library already holds finalizes once its
    // album wants no more tracks.
    fn already_held_settle(&self) -> Option<Settle> {
        match self.target {
            PassTarget::OpenAlbum(album) if self.already_held => match album.wants_tracks {
                Fact::Known(true) => None,
                Fact::Known(false) => Some(Settle::Finalize),
                Fact::Unknown => Some(Settle::Defer),
            },
            PassTarget::OpenAlbum(_) | PassTarget::TerminalAlbum(_) | PassTarget::Untargeted => {
                None
            }
        }
    }

    fn partial_settle(&self) -> Option<Settle> {
        self.transfer.and_then(
            |transfer| match (transfer.remove_failed, transfer.newest_grab) {
                (Fact::Known(false), _) => Some(Settle::LeaveOnClient),
                (Fact::Known(true), Some(GrabStatus::Failed)) => Some(Settle::RemoveRetiredBatch),
                (Fact::Known(true), _) => None,
                (Fact::Unknown, _) => Some(Settle::Defer),
            },
        )
    }

    // Only an album that still wants tracks can hold a download stuck.
    fn zero_import_settle(&self) -> Settle {
        let album = match self.target {
            PassTarget::OpenAlbum(album) | PassTarget::TerminalAlbum(album) => album,
            PassTarget::Untargeted => return Settle::ZeroImport(ZeroImport::UntargetedBatch),
        };
        match album.wants_tracks {
            Fact::Known(true) if ZERO_PROGRESS_RETIRE_TICKS <= self.zero_progress_ticks => {
                Settle::ZeroImport(ZeroImport::RetireStuck {
                    reason: self.stuck_reason,
                    album_id: album.id,
                })
            }
            Fact::Known(true) => Settle::ZeroImport(ZeroImport::Count),
            Fact::Known(false) => Settle::ZeroImport(ZeroImport::Reset),
            Fact::Unknown => Settle::Defer,
        }
    }
}

// How a pass settles. `Defer` writes nothing, removes nothing and leaves the
// zero-progress count as it was, so the next tick judges the download again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Settle {
    Finalize,
    SkipGoneAlbum,
    RetireTransferFailed(TransferFacts),
    LeaveOnClient,
    RemoveRetiredBatch,
    ZeroImport(ZeroImport),
    Defer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZeroImport {
    Count,
    RetireStuck { reason: DrainReason, album_id: i64 },
    Reset,
    UntargetedBatch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrainReason {
    // Its content path was deleted outside cider (ENOENT) before the import ran.
    SourceGone,
    // No new file for `ZERO_PROGRESS_RETIRE_TICKS` ticks while its album wanted
    // tracks, its last pass refusing a file for a reason other than track matching.
    ZeroProgress,
    // As `ZeroProgress`, but the last pass refused every file by track matching:
    // the release does not match the album (a wrong edition, say).
    Unmatched,
    // As `Unmatched`, with at least one file refused for lying far from every
    // length MusicBrainz lists for the track at its own number.
    LengthRefused,
    // Its files will never import, so the release is blocklisted for good.
    NoImportableAudio,
    // A Soulseek batch ended with files its peer did not deliver; the files
    // that arrived had their import pass. The peer and folder are blocklisted.
    TransferFailed {
        failures: TransferFailures,
        remove_failed: Fact<bool>,
    },
    // A batch with no library target that landed nothing within the grace; most
    // likely its album is not in the library, and one added later may want it.
    UntargetedUnimported {
        remove_failed: Fact<bool>,
    },
}

impl DrainReason {
    pub fn for_stuck_download(outcomes: &[MusicImportOutcome]) -> Self {
        let refused_by_track_matching = !outcomes.is_empty()
            && outcomes.iter().all(|outcome| {
                matches!(
                    outcome,
                    MusicImportOutcome::NoTrackMatch { .. }
                        | MusicImportOutcome::LengthRefused { .. }
                )
            });
        let refused_on_length = outcomes
            .iter()
            .any(|outcome| matches!(outcome, MusicImportOutcome::LengthRefused { .. }));
        match (refused_by_track_matching, refused_on_length) {
            (true, true) => Self::LengthRefused,
            (true, false) => Self::Unmatched,
            (false, _) => Self::ZeroProgress,
        }
    }

    // The leg's only durable record of why a download retired: `track_history`
    // has no reason column.
    pub fn stored(self) -> FailureReason {
        match self {
            Self::SourceGone => FailureReason::SourceGone,
            Self::ZeroProgress => FailureReason::NothingNew,
            Self::Unmatched => FailureReason::NoTrackMatch,
            Self::LengthRefused => FailureReason::LengthRefused,
            Self::NoImportableAudio => FailureReason::NoAudioFile,
            Self::TransferFailed { failures, .. } => {
                FailureReason::TransferFailed(failures.to_string())
            }
            Self::UntargetedUnimported { .. } => FailureReason::NoLibraryTitle,
        }
    }

    // A release that brought its album nothing new is the matcher's verdict; one
    // holding no importable file never will hold one; a peer that would not
    // deliver all of it may deliver another time.
    pub const fn blocklist_kind(self) -> Option<BlocklistKind> {
        match self {
            Self::Unmatched | Self::LengthRefused | Self::ZeroProgress => {
                Some(BlocklistKind::Matcher {
                    version: MatcherVersion::new(cider_import::MATCHER_VERSION),
                })
            }
            Self::NoImportableAudio => Some(BlocklistKind::Permanent),
            Self::TransferFailed { .. } => Some(BlocklistKind::Temporary),
            Self::SourceGone | Self::UntargetedUnimported { .. } => None,
        }
    }

    // A copy that matched nothing or brought nothing new is one more search that
    // found the album nothing.
    pub const fn found_the_album_nothing(self) -> bool {
        matches!(
            self,
            Self::ZeroProgress | Self::Unmatched | Self::LengthRefused
        )
    }

    // A peer that did not deliver is no reason to hold the album back from its
    // next search, so its still file-less tracks get no `Failed` rows.
    pub const fn delays_the_album(self) -> bool {
        !matches!(self, Self::TransferFailed { .. })
    }

    // A transfer-failed or untargeted retirement leaves its client only while
    // `remove_failed_from_client` reads on.
    pub fn removes_from_client(self) -> bool {
        match self {
            Self::TransferFailed { remove_failed, .. }
            | Self::UntargetedUnimported { remove_failed } => remove_failed == Fact::Known(true),
            Self::SourceGone
            | Self::ZeroProgress
            | Self::Unmatched
            | Self::LengthRefused
            | Self::NoImportableAudio => true,
        }
    }
}

#[cfg(test)]
mod test;
