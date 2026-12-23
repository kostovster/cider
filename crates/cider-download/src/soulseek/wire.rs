//! What slskd's REST API takes and answers, and how the times in it read.

use cider_common::{redact, slsk};
use jiff::civil::DateTime;
use jiff::tz::TimeZone;
use jiff::{Error as TimeError, Timestamp};
use serde::{Deserialize, Serialize};

use crate::client::DownloadError;

use super::call::{self, SlskdCall};

// slskd 0.26.2 words a file's enqueue failure in one of two forms: this one
// for a file it already holds a live transfer of (an album grabbed again finds
// it queued, not refused), and `Error: <exception text>` for one it could not
// enqueue. Any other wording is counted as another reason.
const ALREADY_QUEUED: &str = "Skipped: Already in progress";
// slskd writes a time it read back from its database as UTC with no offset.
const SLSKD_UTC_WITHOUT_OFFSET: &str = "%Y-%m-%dT%H:%M:%S%.f";

#[derive(Debug, Serialize)]
pub(super) struct DirectoryRequest<'a> {
    pub(super) directory: &'a str,
}

#[derive(Debug, Deserialize)]
pub(super) struct SlskdDirectoryListing {
    #[serde(default)]
    pub(super) name: String,
    #[serde(default)]
    pub(super) files: Vec<SlskdFile>,
}

#[derive(Debug, Serialize)]
pub(super) struct EnqueueFile {
    pub(super) filename: String,
    pub(super) size: u64,
}

#[derive(Debug, Serialize)]
pub(super) struct BatchRequest<'req> {
    pub(super) username: &'req str,
    pub(super) files: &'req [EnqueueFile],
    pub(super) options: BatchOptions<'req>,
}

#[derive(Debug, Serialize)]
pub(super) struct BatchOptions<'req> {
    pub(super) destination: &'req str,
}

#[derive(Debug, Deserialize)]
pub(super) struct BatchEnqueued {
    batch: EnqueuedBatch,
    failures: Vec<EnqueueFailure>,
}

impl BatchEnqueued {
    pub(super) fn transfer_ids(&self) -> impl Iterator<Item = String> + use<'_> {
        self.batch
            .transfers
            .iter()
            .map(|transfer| transfer.id.clone())
    }

    pub(super) fn refusal(&self, files: usize) -> Result<(), DownloadError> {
        let refused: Vec<&str> = self
            .failures
            .iter()
            .map(|failure| failure.message.as_str())
            .filter(|message| *message != ALREADY_QUEUED)
            .collect();
        if refused.is_empty() {
            Ok(())
        } else {
            Err(call::not_queued(&refused, files))
        }
    }
}

#[derive(Debug, Deserialize)]
struct EnqueuedBatch {
    transfers: Vec<EnqueuedTransfer>,
}

#[derive(Debug, Deserialize)]
struct EnqueuedTransfer {
    id: String,
}

#[derive(Debug, Deserialize)]
struct EnqueueFailure {
    message: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct SlskdUserDownloads {
    pub(super) username: String,
    #[serde(default)]
    pub(super) directories: Vec<SlskdDirectoryDownloads>,
}

#[derive(Debug, Deserialize)]
pub(super) struct SlskdDirectoryDownloads {
    pub(super) directory: String,
    #[serde(default)]
    pub(super) files: Vec<SlskdFile>,
}

#[derive(Debug, Deserialize)]
pub(super) struct SlskdFile {
    #[serde(default)]
    pub(super) id: String,
    pub(super) filename: String,
    #[serde(default)]
    pub(super) state: String,
    #[serde(default, deserialize_with = "slsk::stated_number")]
    pub(super) size: Option<u64>,
    #[serde(rename = "bytesTransferred", default)]
    pub(super) bytes_transferred: u64,
    // slskd reports averageSpeed as a computed float (bytes/sec), not an
    // integer; deserialize as f64 and round at the aggregation site.
    #[serde(rename = "averageSpeed", default)]
    pub(super) average_speed: f64,
    #[serde(rename = "requestedAt", default)]
    pub(super) requested_at: Option<String>,
    #[serde(rename = "enqueuedAt", default)]
    pub(super) enqueued_at: Option<String>,
    #[serde(rename = "startedAt", default)]
    pub(super) started_at: Option<String>,
    #[serde(rename = "endedAt", default)]
    pub(super) ended_at: Option<String>,
}

impl SlskdFile {
    pub(super) fn size_or_zero(&self) -> u64 {
        self.size.unwrap_or_default()
    }

    // A time that reads in neither slskd form is left out and logged at DEBUG:
    // it would repeat for the same record on every queue read.
    pub(super) fn time(&self, field: TimeField) -> Option<Timestamp> {
        let text = match field {
            TimeField::Requested => &self.requested_at,
            TimeField::Enqueued => &self.enqueued_at,
            TimeField::Started => &self.started_at,
            TimeField::Ended => &self.ended_at,
        };
        text.as_deref().and_then(|text| {
            parse_slskd_time(text)
                .inspect_err(|err| {
                    tracing::debug!(
                        transfer_id = %redact::log_excerpt(&self.id),
                        field = ?field,
                        error = %err,
                        "a slskd transfer time reads in neither form; leaving it out of the batch's peer-queue day"
                    );
                })
                .ok()
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TimeField {
    Requested,
    Enqueued,
    Started,
    Ended,
}

impl TimeField {
    pub(super) const ALL: [Self; 4] = [Self::Requested, Self::Enqueued, Self::Started, Self::Ended];
}

// slskd's event record; `data` is the event's own JSON, held as a string.
#[derive(Debug, Deserialize)]
pub(super) struct SlskdEvent {
    timestamp: String,
    #[serde(rename = "type")]
    pub(super) kind: String,
    data: String,
}

impl SlskdEvent {
    pub(super) fn time(&self) -> Option<Timestamp> {
        parse_slskd_time(&self.timestamp).ok()
    }

    pub(super) fn completion(&self) -> Result<SlskdFileComplete, DownloadError> {
        SlskdCall::Events.decode(self.data.as_bytes())
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct SlskdFileComplete {
    #[serde(rename = "localFilename")]
    pub(super) local_filename: String,
    pub(super) transfer: SlskdCompletedTransfer,
}

#[derive(Debug, Deserialize)]
pub(super) struct SlskdCompletedTransfer {
    pub(super) id: String,
}

fn parse_slskd_time(text: &str) -> Result<Timestamp, TimeError> {
    text.parse::<Timestamp>().or_else(|_not_rfc3339| {
        DateTime::strptime(SLSKD_UTC_WITHOUT_OFFSET, text)
            .and_then(|at| at.to_zoned(TimeZone::UTC))
            .map(|at| at.timestamp())
    })
}

#[cfg(test)]
mod test {
    use jiff::Timestamp;

    use super::parse_slskd_time;

    #[test]
    fn slskd_timestamps_read_with_or_without_an_offset() {
        let utc = parse_slskd_time("2026-11-08T19:10:34.9865841Z").ok();
        assert_eq!(
            (true, utc, utc, None),
            (
                utc.is_some(),
                parse_slskd_time("2026-11-08T19:10:34.9865841").ok(),
                parse_slskd_time("2026-11-08T21:10:34.9865841+02:00").ok(),
                parse_slskd_time("yesterday").ok(),
            ),
            "an offset-less slskd time is UTC, and text that is no time reads as none",
        );
    }

    #[test]
    fn an_slskd_time_reads_with_up_to_nine_fraction_digits() {
        assert_eq!(
            [
                Some("2026-11-08T19:10:34.9865841Z"),
                Some("2026-11-08T19:10:34Z"),
                Some("2026-11-08T19:10:34.9865841Z"),
                Some("2026-11-08T19:10:34.9865841Z"),
                None,
                None,
                None,
            ]
            .map(|expected| expected.map(instant)),
            [
                "2026-11-08T19:10:34.9865841",
                "2026-11-08T19:10:34",
                "2026-11-08T19:10:34.9865841Z",
                "2026-11-08T21:10:34.9865841+02:00",
                "2026-11-08T19:10:34.1234567891",
                "2026-11-08 19:10:34",
                "",
            ]
            .map(|text| parse_slskd_time(text).ok()),
        );
    }

    fn instant(text: &str) -> Timestamp {
        text.parse().expect("the instant parses")
    }
}
