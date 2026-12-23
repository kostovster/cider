use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};

use jiff::Timestamp;

use cider_download::DownloadClientId;
use cider_import::music::Listings;
use cider_metadata::{MetadataError, TrackListings};

use crate::music::DownloadKey;

// Wall clock, not ticks: how long a download whose files need the lengths
// MusicBrainz lists waits for it to answer before its stored lengths alone judge.
const LISTINGS_WAIT_SECS: i64 = 24 * 60 * 60;

// no_track_match counts the files that resolved no album or no track slot.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ZeroImportReasons {
    no_track_match: usize,
    length_refused: usize,
    held_track: usize,
    competing_claim: usize,
    conflict: usize,
    skipped_identical: usize,
    imported: usize,
}

impl ZeroImportReasons {
    pub fn tally(outcomes: &[cider_import::music::MusicImportOutcome]) -> Self {
        use cider_import::music::MusicImportOutcome as Outcome;
        let mut reasons = Self::default();
        for outcome in outcomes {
            match outcome {
                Outcome::Imported { .. } | Outcome::Replaced { .. } => reasons.imported += 1,
                Outcome::SkippedIdentical { .. } => reasons.skipped_identical += 1,
                Outcome::Conflict { .. } => reasons.conflict += 1,
                Outcome::NoTrackMatch { .. } => reasons.no_track_match += 1,
                Outcome::LengthRefused { .. } => reasons.length_refused += 1,
                Outcome::ContestedSlot { held: true, .. } => reasons.held_track += 1,
                Outcome::ContestedSlot { held: false, .. } => reasons.competing_claim += 1,
                Outcome::SkippedNonUtf8Path { .. }
                | Outcome::RemovedAsCopy { .. }
                | Outcome::RecordedOnAnotherAlbum { .. }
                | Outcome::TaggedForAnotherAlbum { .. } => {}
            }
        }
        reasons
    }
}

impl std::fmt::Display for ZeroImportReasons {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "no_track_match={} length_refused={} held_track={} competing_claim={} conflict={} \
             skipped_identical={} imported={}",
            self.no_track_match,
            self.length_refused,
            self.held_track,
            self.competing_claim,
            self.conflict,
            self.skipped_identical,
            self.imported,
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ZeroImportResult {
    pub files: usize,
    pub reasons: ZeroImportReasons,
}

/// How many ticks in a row each completed download, keyed by its client and
/// handle, imported nothing, the zero-import result last logged for it and
/// since when MusicBrainz has not answered for its tracks' lengths; held in
/// memory, so a restart starts every count and wait over and logs each result
/// again.
#[derive(Debug, Default)]
pub struct ZeroProgressTracker {
    counts: HashMap<DownloadKey, u32>,
    logged: HashMap<DownloadKey, ZeroImportResult>,
    unanswered_since: HashMap<DownloadKey, Unanswered>,
}

impl ZeroProgressTracker {
    // Records `result` as the download's last logged one, answering whether it
    // differs from the one logged before.
    pub fn zero_import_changed(&mut self, download: DownloadKey, result: ZeroImportResult) -> bool {
        self.logged
            .insert(download, result)
            .is_none_or(|logged| logged != result)
    }

    pub fn note(&mut self, download: DownloadKey) -> u32 {
        let counter = self.counts.entry(download).or_default();
        *counter += 1;
        *counter
    }

    pub fn next(&self, download: &DownloadKey) -> u32 {
        self.counts.get(download).map_or(1, |count| count + 1)
    }

    pub fn clear(&mut self, download: &DownloadKey) {
        self.counts.remove(download);
    }

    // Past the wait since MusicBrainz first failed to answer for the download,
    // its files are judged on their tracks' stored lengths alone from then on.
    pub fn listings<'source>(
        &self,
        download: &DownloadKey,
        source: &'source dyn TrackListings,
        now: Timestamp,
    ) -> Listings<'source> {
        match self.unanswered_since.get(download) {
            Some(unanswered)
                if LISTINGS_WAIT_SECS <= now.as_second() - unanswered.since.as_second() =>
            {
                Listings::StoredOnly
            }
            Some(_) | None => Listings::Ask(source),
        }
    }

    // Records that MusicBrainz did not answer for the download, warning once
    // per run of such ticks.
    pub fn listings_unanswered(
        &mut self,
        download: DownloadKey,
        external_id: &str,
        err: &MetadataError,
        now: Timestamp,
    ) {
        match self.unanswered_since.entry(download) {
            Entry::Occupied(_) => tracing::debug!(
                external_id = %external_id,
                error = %err,
                "music import loop still waits for MusicBrainz to answer for a download's tracks' lengths",
            ),
            Entry::Vacant(entry) => {
                entry.insert(Unanswered {
                    since: now,
                    judged_alone: false,
                });
                tracing::warn!(
                    external_id = %external_id,
                    error = %err,
                    "music import loop left a download for a later tick: MusicBrainz did not answer for its tracks' lengths",
                );
            }
        }
    }

    // Notes a judged pass: one MusicBrainz answered ends the run of unanswered
    // ticks, one the stored lengths alone judged keeps it; either says so once.
    pub fn listings_answered(
        &mut self,
        download: &DownloadKey,
        external_id: &str,
        listings: Listings<'_>,
    ) {
        let first = match listings {
            Listings::Ask(_) => self.unanswered_since.remove(download).is_some(),
            Listings::StoredOnly => self
                .unanswered_since
                .get_mut(download)
                .is_some_and(|unanswered| !std::mem::replace(&mut unanswered.judged_alone, true)),
        };
        if first {
            tracing::info!(
                external_id = %external_id,
                stored_lengths_alone = matches!(listings, Listings::StoredOnly),
                "music import loop judged a download MusicBrainz had not answered for",
            );
        }
    }

    // Keeps the maps bounded across ticks.
    pub fn retain_client(&mut self, client: DownloadClientId, live: &HashSet<DownloadKey>) {
        let listed = |download: &DownloadKey| !download.is_on(client) || live.contains(download);
        self.counts.retain(|download, _| listed(download));
        self.logged.retain(|download, _| listed(download));
        self.unanswered_since.retain(|download, _| listed(download));
    }
}

#[derive(Debug, Clone, Copy)]
struct Unanswered {
    since: Timestamp,
    judged_alone: bool,
}

#[cfg(test)]
mod test;
