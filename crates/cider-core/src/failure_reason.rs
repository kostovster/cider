use std::fmt;

/// Why a grab, an import or a release came to nothing. Its `Display` is the
/// sentence cider stores and serves; each has its words for the operator in
/// `web/src/lib/failure-reasons.ts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FailureReason {
    /// No download progress within the stall time.
    Stalled,
    /// The download left its client before it completed.
    Vanished,
    /// The download client gave it up, in the client's own words.
    ClientError(String),
    /// Soulseek peers did not deliver every file, counted by what went wrong.
    TransferFailed(String),
    /// The finished download's files were gone before the import.
    SourceGone,
    NoVideoFile,
    NoAudioFile,
    /// Its movie file is too small for the movie's runtime.
    TooSmallForRuntime,
    /// Its video's length refused it.
    VideoLength(LengthRefusal),
    /// None of its files is an episode the library lacks.
    NoWantedEpisode,
    /// Its series left the library, or nothing of it was monitored or grabbed.
    EpisodesUnwanted,
    /// One episode the grab was made for is not in it.
    EpisodeMissing,
    NoTrackMatch,
    /// Like [`Self::NoTrackMatch`], some of it by the tracks' lengths.
    LengthRefused,
    /// It brought its album no file the library lacked.
    NothingNew,
    WantedTrackMissing,
    /// Another file holds the name the wanted track's would take.
    TrackNameTaken,
    /// It was grabbed for no title of the library, and landed nothing.
    NoLibraryTitle,
    /// Another file is at `destination`.
    ImportConflict {
        destination: String,
    },
    /// The client took it, but cider could not record the grab.
    GrabUnrecorded,
    /// Refused twice when it was grabbed, the last time for this.
    RefusedTwice(String),
    /// Its download served another title that waited on it.
    ImportedForAnother,
    DeletedByOperator,
    TitleDeleted,
    TrackDeleted,
    RequestTakenBack,
    /// A sentence no writer stores.
    #[cfg(any(test, feature = "test-util"))]
    Unlisted(String),
}

impl fmt::Display for FailureReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stalled => f.write_str("stalled: no download progress within the stall TTL"),
            Self::Vanished => f.write_str("download vanished from the client before completing"),
            Self::ClientError(said) => write!(f, "download client reported an error: {said}"),
            Self::TransferFailed(counts) => f.write_str(counts),
            Self::SourceGone => {
                f.write_str("completed download's source files were deleted outside cider")
            }
            Self::NoVideoFile => {
                f.write_str("completed download holds no video file cider imports")
            }
            Self::NoAudioFile => {
                f.write_str("completed download holds no audio file in a format cider imports")
            }
            Self::TooSmallForRuntime => {
                f.write_str("completed download's movie file is too small for the movie's runtime")
            }
            Self::VideoLength(refusal) => refusal.fmt(f),
            Self::NoWantedEpisode => {
                f.write_str("completed download matched no wanted episode in the library")
            }
            Self::EpisodesUnwanted => f.write_str(
                "completed download matched no episode the library wants \
                 (series removed, or none monitored or grabbed); release not blocklisted",
            ),
            Self::EpisodeMissing => f.write_str("grab completed without landing this episode"),
            Self::NoTrackMatch => f.write_str("completed download matched no track of its album"),
            Self::LengthRefused => f.write_str(
                "completed download landed no file: each matched no track of its album or \
                 lay more than 10 s from every length MusicBrainz lists for its track",
            ),
            Self::NothingNew => f.write_str(
                "completed download imported no new files across repeated ticks while its \
                 album still wanted tracks",
            ),
            Self::WantedTrackMissing => {
                f.write_str("the download holds no copy of the wanted track")
            }
            Self::TrackNameTaken => {
                f.write_str("another file holds the wanted track's name in its album's folder")
            }
            Self::NoLibraryTitle => f.write_str(
                "completed download with no library target imported nothing within a day of \
                 its grab",
            ),
            Self::ImportConflict { destination } => {
                write!(f, "import conflict: {destination} already exists")
            }
            Self::GrabUnrecorded => f.write_str("grab failed before it could be recorded"),
            Self::RefusedTwice(refusal) => write!(f, "grab refused twice: {refusal}"),
            Self::ImportedForAnother => f.write_str("its download was imported for another title"),
            Self::DeletedByOperator => f.write_str("deleted by operator"),
            Self::TitleDeleted => f.write_str("its library title was deleted"),
            Self::TrackDeleted => f.write_str("the track it was grabbed for was deleted"),
            Self::RequestTakenBack => f.write_str("the request it was grabbed for was taken back"),
            #[cfg(any(test, feature = "test-util"))]
            Self::Unlisted(reason) => f.write_str(reason),
        }
    }
}

/// Why a video file was refused for how long it is. Its `Display` is the
/// sentence cider stores.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LengthRefusal {
    /// It is `minutes` long where the title is `of_minutes`.
    TooShort { minutes: u64, of_minutes: u64 },
    /// It states no length cider reads, so it replaced no file.
    Unstated,
    /// A file it would replace states no length cider reads, so that file
    /// stayed.
    HeldUnstated,
}

impl LengthRefusal {
    /// Whether the refused file itself is at fault, not the held one.
    #[must_use]
    pub const fn blames_the_release(self) -> bool {
        match self {
            Self::TooShort { .. } | Self::Unstated => true,
            Self::HeldUnstated => false,
        }
    }
}

impl fmt::Display for LengthRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooShort {
                minutes,
                of_minutes,
            } => write!(
                f,
                "completed download's video is only {minutes} of {of_minutes} minutes long"
            ),
            Self::Unstated => f.write_str(
                "completed download's video states no length cider can read, so it replaced \
                 no file",
            ),
            Self::HeldUnstated => f.write_str(
                "the file in the library states no length cider can read, so it was not replaced",
            ),
        }
    }
}

#[cfg(any(test, feature = "test-util"))]
impl From<&str> for FailureReason {
    fn from(reason: &str) -> Self {
        Self::Unlisted(reason.to_owned())
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use super::{FailureReason, LengthRefusal};

    // Read by `failure-reasons.test.ts` too, which has to find words for each.
    const SHARED_CASES: &str = include_str!("../tests/failure_reasons.json");

    #[test]
    fn every_reason_is_a_case_the_browser_has_words_for() {
        let stored: Vec<String> = std::iter::successors(Some(FailureReason::Stalled), after)
            .map(|reason| reason.to_string())
            .collect();

        assert_eq!(
            serde_json::from_str::<Vec<String>>(SHARED_CASES).expect("the case file parses"),
            stored,
        );
    }

    // Each reason names the next, so a new one does not compile until it has its
    // place here, and with it its case.
    fn after(reason: &FailureReason) -> Option<FailureReason> {
        match reason {
            FailureReason::Stalled => Some(FailureReason::Vanished),
            FailureReason::Vanished => Some(FailureReason::ClientError("disk full".to_owned())),
            FailureReason::ClientError(_said) => Some(FailureReason::TransferFailed(
                "3 of 12 files did not transfer: 2 timed out, 1 failed".to_owned(),
            )),
            FailureReason::TransferFailed(_counts) => Some(FailureReason::SourceGone),
            FailureReason::SourceGone => Some(FailureReason::NoVideoFile),
            FailureReason::NoVideoFile => Some(FailureReason::NoAudioFile),
            FailureReason::NoAudioFile => Some(FailureReason::TooSmallForRuntime),
            FailureReason::TooSmallForRuntime => {
                Some(FailureReason::VideoLength(LengthRefusal::TooShort {
                    minutes: 6,
                    of_minutes: 107,
                }))
            }
            FailureReason::VideoLength(LengthRefusal::TooShort { .. }) => {
                Some(FailureReason::VideoLength(LengthRefusal::Unstated))
            }
            FailureReason::VideoLength(LengthRefusal::Unstated) => {
                Some(FailureReason::VideoLength(LengthRefusal::HeldUnstated))
            }
            FailureReason::VideoLength(LengthRefusal::HeldUnstated) => {
                Some(FailureReason::NoWantedEpisode)
            }
            FailureReason::NoWantedEpisode => Some(FailureReason::EpisodesUnwanted),
            FailureReason::EpisodesUnwanted => Some(FailureReason::EpisodeMissing),
            FailureReason::EpisodeMissing => Some(FailureReason::NoTrackMatch),
            FailureReason::NoTrackMatch => Some(FailureReason::LengthRefused),
            FailureReason::LengthRefused => Some(FailureReason::NothingNew),
            FailureReason::NothingNew => Some(FailureReason::WantedTrackMissing),
            FailureReason::WantedTrackMissing => Some(FailureReason::TrackNameTaken),
            FailureReason::TrackNameTaken => Some(FailureReason::NoLibraryTitle),
            FailureReason::NoLibraryTitle => Some(FailureReason::ImportConflict {
                destination: "/library/tv/Silo/Season 01/Silo - S01E01.mkv".to_owned(),
            }),
            FailureReason::ImportConflict { .. } => Some(FailureReason::GrabUnrecorded),
            FailureReason::GrabUnrecorded => {
                Some(FailureReason::RefusedTwice("no seeders".to_owned()))
            }
            FailureReason::RefusedTwice(_refusal) => Some(FailureReason::ImportedForAnother),
            FailureReason::ImportedForAnother => Some(FailureReason::DeletedByOperator),
            FailureReason::DeletedByOperator => Some(FailureReason::TitleDeleted),
            FailureReason::TitleDeleted => Some(FailureReason::TrackDeleted),
            FailureReason::TrackDeleted => Some(FailureReason::RequestTakenBack),
            FailureReason::RequestTakenBack | FailureReason::Unlisted(_) => None,
        }
    }
}
