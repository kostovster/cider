//! What an import, an adopt or a rescan did with each file, and why a file
//! resolved no track.

use cider_core::QualityTier;

/// A track that landed (fresh import or idempotent skip/adopt).
///
/// Carries everything the album-grain event payload needs — captured during the
/// per-file loop so the Phase-2 event build never re-reads the file's tags (the
/// tag artist, load-bearing for a compilation's payload, is gone by then).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LandedTrack {
    /// The track id the file backs.
    pub track_id: i64,
    /// Disc number of the track.
    pub disc: u16,
    /// Track number of the track within its disc.
    pub track: u16,
    /// Track title.
    pub title: String,
    /// Per-track artist from the file's own tag, for a compilation's payload.
    /// `None` on any other album and when the tag named no artist.
    pub artist: Option<String>,
    /// The stored file's library path.
    pub path: String,
    /// The file it landed from: a download's, or where a library file lay.
    pub source: String,
    /// The stored file's size in bytes.
    pub size_bytes: u64,
    /// The resolved quality tier, when classified.
    pub quality: Option<QualityTier>,
}

/// What the music import, the adopt or a rescan did with one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MusicImportOutcome {
    /// A fresh track file landed in the library.
    Imported {
        /// The album id the track belongs to.
        album_id: i64,
        /// The landed track's payload data.
        landed: LandedTrack,
    },
    /// The destination existed with byte-identical content, or held this track's
    /// file from an earlier pass (possibly rewritten in place since); the
    /// re-import was an idempotent no-op (or the file was adopted into the DB if
    /// it had no row).
    SkippedIdentical {
        /// The album id the track belongs to.
        album_id: i64,
        /// The skipped/adopted track's payload data.
        landed: LandedTrack,
    },
    /// The destination held another file — other sound, or a file recorded for
    /// another track; nothing was imported and a conflict event was emitted
    /// (never overwrite).
    Conflict {
        /// The album id the track belongs to.
        album_id: i64,
        /// The source path that could not be imported.
        source: String,
        /// The conflicting destination path.
        destination: String,
    },
    /// The file resolved no `(album, disc, track)` match — neither the strict
    /// release-group path nor the ID3 fallback resolved an album, or no track sits
    /// at its resolved slot / title. It did NOT land at track 0 and did NOT abort
    /// its siblings (fail-loud).
    NoTrackMatch {
        /// The source file that matched no track.
        source: String,
    },
    /// The file of a grabbed download claimed its own track number and lies
    /// more than 10 s from every length MusicBrainz lists for that track, so it
    /// landed nowhere.
    LengthRefused {
        /// The album id the refused track belongs to.
        album_id: i64,
        /// The track the file claimed.
        track_id: i64,
        /// The refused file.
        source: String,
        /// The file's length in milliseconds.
        file_ms: i64,
        /// The track's stored length in milliseconds.
        track_ms: i64,
    },
    /// The file matched a track of the album and nothing landed: the track
    /// already holds a recorded file, or the file's claim yielded when its file
    /// set settled (another file claims the track more strongly, or a claim as
    /// strong competes for it; in the import two claims as written both stand,
    /// and the first to land takes the track). Unlike a [`Self::NoTrackMatch`]
    /// the file did match a track of the album.
    ContestedSlot {
        /// The album id the contested track belongs to.
        album_id: i64,
        /// The contested track's id.
        track_id: i64,
        /// The source file whose claim yielded.
        source: String,
        /// The source file's length in milliseconds, when its stream declares
        /// one.
        duration_ms: Option<i64>,
        /// Whether the track already holds a recorded file; otherwise the claim
        /// yielded to another claim of the file set.
        held: bool,
    },
    /// The file held what the file its track keeps holds, as well or worse,
    /// and was deleted from disk.
    RemovedAsCopy {
        /// The album id the copy's track belongs to.
        album_id: i64,
        /// The track whose kept file holds the copy's content.
        track_id: i64,
        /// The deleted copy.
        source: String,
        /// The file the track keeps.
        kept: String,
    },
    /// The file was a better copy of its track's recorded file: it took the
    /// track, and the replaced file was deleted from disk.
    Replaced {
        /// The album id the track belongs to.
        album_id: i64,
        /// The better copy's payload data, at the path it lies at now.
        landed: LandedTrack,
        /// The replaced file.
        replaced: String,
    },
    /// The file is already recorded on a track of another album; that record
    /// stays as it is and nothing landed.
    RecordedOnAnotherAlbum {
        /// The album id the adopt was for.
        album_id: i64,
        /// The file another album records.
        source: String,
    },
    /// The adopt read a file whose tags name another album and whose title
    /// lands on no track of the adopted album. Nothing landed.
    TaggedForAnotherAlbum {
        /// The album id the adopt was for.
        album_id: i64,
        /// The file whose tags name another album.
        source: String,
    },
    /// The file's path is not valid UTF-8, so it cannot be stored losslessly in
    /// the `TEXT` `path` column — skipped, never adopted, so two
    /// distinct non-UTF-8 paths can never collide on one lossy `U+FFFD` key.
    SkippedNonUtf8Path {
        /// A lossy rendering of the skipped path, for the run summary only —
        /// never stored and never used as an idempotency key.
        path: String,
    },
}

impl MusicImportOutcome {
    /// The album this outcome landed a file on, a better copy replacing a held
    /// file included; `None` for any other outcome.
    #[must_use]
    pub const fn landed_album_id(&self) -> Option<i64> {
        match self {
            Self::Imported { album_id, .. } | Self::Replaced { album_id, .. } => Some(*album_id),
            Self::SkippedIdentical { .. }
            | Self::RemovedAsCopy { .. }
            | Self::Conflict { .. }
            | Self::NoTrackMatch { .. }
            | Self::LengthRefused { .. }
            | Self::ContestedSlot { .. }
            | Self::RecordedOnAnotherAlbum { .. }
            | Self::TaggedForAnotherAlbum { .. }
            | Self::SkippedNonUtf8Path { .. } => None,
        }
    }

    pub(super) const fn album_id(&self) -> Option<i64> {
        match self {
            Self::Imported { album_id, .. }
            | Self::SkippedIdentical { album_id, .. }
            | Self::Conflict { album_id, .. }
            | Self::LengthRefused { album_id, .. }
            | Self::ContestedSlot { album_id, .. }
            | Self::RemovedAsCopy { album_id, .. }
            | Self::Replaced { album_id, .. }
            | Self::RecordedOnAnotherAlbum { album_id, .. }
            | Self::TaggedForAnotherAlbum { album_id, .. } => Some(*album_id),
            Self::NoTrackMatch { .. } | Self::SkippedNonUtf8Path { .. } => None,
        }
    }

    pub(super) const fn landed(&self) -> Option<&LandedTrack> {
        match self {
            Self::Imported { landed, .. }
            | Self::SkippedIdentical { landed, .. }
            | Self::Replaced { landed, .. } => Some(landed),
            Self::Conflict { .. }
            | Self::NoTrackMatch { .. }
            | Self::LengthRefused { .. }
            | Self::ContestedSlot { .. }
            | Self::RemovedAsCopy { .. }
            | Self::RecordedOnAnotherAlbum { .. }
            | Self::TaggedForAnotherAlbum { .. }
            | Self::SkippedNonUtf8Path { .. } => None,
        }
    }
}

/// Why a file resolved no track of its album, as
/// [`MusicImportPipeline::explain_refusal`](super::MusicImportPipeline::explain_refusal)
/// reconstructs it for the operator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackRefusal {
    /// The disc the file resolved to: its tag, its name, an enclosing `Disc N`
    /// folder, else 1.
    pub disc: u16,
    /// The track number the file resolved to (its tag, else its name), when
    /// one did.
    pub track: Option<u16>,
    /// The file's title tag, when tagged.
    pub tag_title: Option<String>,
    /// The title of the album's track at `(disc, track)`, when it has one.
    pub slot_title: Option<String>,
    /// Why no track took the file.
    pub reason: RefusalReason,
}

/// Why a file resolved no track of its album.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusalReason {
    /// The album is no longer in the library.
    NoAlbum,
    /// No track number resolved from the tags or the file name. A file without
    /// a release-group tag can still take a track by its title alone, and did
    /// not: its title agrees with no single track of its disc.
    NoTrackNumber,
    /// The album has no track at the resolved disc and number, and relocation
    /// (by recording id, by the number counted straight through the discs, or
    /// by title) found none either.
    NoSlot,
    /// The album's track at the resolved slot carries a title the file's does
    /// not agree with.
    TitleDisagrees,
    /// The album has a track at the resolved slot, and the file carries no
    /// title tag to compare with it.
    Untitled,
}

impl RefusalReason {
    /// The reason as the operator reads it in a log line.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::NoAlbum => "the album is not in the library",
            Self::NoTrackNumber => "no track number resolved from the tags or the file name",
            Self::NoSlot => {
                "the album has no track at this disc and number, and none to relocate it to"
            }
            Self::TitleDisagrees => "the title disagrees with the track at this disc and number",
            Self::Untitled => {
                "the file has no title tag to compare with the track at this disc and number"
            }
        }
    }
}

#[cfg(test)]
mod test {
    use super::{LandedTrack, MusicImportOutcome};

    #[test]
    fn outcome_album_and_landed_accessors() {
        let landed = LandedTrack {
            track_id: 3,
            disc: 1,
            track: 6,
            title: "T".to_owned(),
            artist: None,
            path: "/x.flac".to_owned(),
            source: "/x.flac".to_owned(),
            size_bytes: 1,
            quality: None,
        };
        let imported = MusicImportOutcome::Imported {
            album_id: 7,
            landed,
        };
        assert_eq!(Some(7), imported.album_id());
        assert_eq!(Some(3), imported.landed().map(|l| l.track_id));

        let nomatch = MusicImportOutcome::NoTrackMatch {
            source: "/y.flac".to_owned(),
        };
        assert_eq!(None, nomatch.album_id());
        assert_eq!(None, nomatch.landed());

        let conflict = MusicImportOutcome::Conflict {
            album_id: 9,
            source: "/s".to_owned(),
            destination: "/d".to_owned(),
        };
        assert_eq!(Some(9), conflict.album_id());
        assert!(conflict.landed().is_none(), "a conflict lands no track");

        let contested = MusicImportOutcome::ContestedSlot {
            album_id: 11,
            track_id: 5,
            source: "/c.flac".to_owned(),
            duration_ms: None,
            held: false,
        };
        assert_eq!(Some(11), contested.album_id());
        assert!(
            contested.landed().is_none(),
            "a yielded claim lands no track"
        );

        let elsewhere = MusicImportOutcome::RecordedOnAnotherAlbum {
            album_id: 13,
            source: "/e.flac".to_owned(),
        };
        assert_eq!(Some(13), elsewhere.album_id());
        assert!(
            elsewhere.landed().is_none(),
            "a file recorded on another album lands no track"
        );
    }

    #[test]
    fn an_outcome_names_the_album_it_landed_a_file_on() {
        let landed = || LandedTrack {
            track_id: 3,
            disc: 1,
            track: 6,
            title: "T".to_owned(),
            artist: None,
            path: "/x.flac".to_owned(),
            source: "/x.flac".to_owned(),
            size_bytes: 1,
            quality: None,
        };
        let source = || "/y.flac".to_owned();
        let outcomes = [
            MusicImportOutcome::Imported {
                album_id: 7,
                landed: landed(),
            },
            MusicImportOutcome::Replaced {
                album_id: 8,
                landed: landed(),
                replaced: source(),
            },
            MusicImportOutcome::SkippedIdentical {
                album_id: 9,
                landed: landed(),
            },
            MusicImportOutcome::Conflict {
                album_id: 9,
                source: source(),
                destination: source(),
            },
            MusicImportOutcome::NoTrackMatch { source: source() },
            MusicImportOutcome::ContestedSlot {
                album_id: 9,
                track_id: 3,
                source: source(),
                duration_ms: None,
                held: true,
            },
            MusicImportOutcome::RemovedAsCopy {
                album_id: 9,
                track_id: 3,
                source: source(),
                kept: source(),
            },
            MusicImportOutcome::RecordedOnAnotherAlbum {
                album_id: 9,
                source: source(),
            },
            MusicImportOutcome::TaggedForAnotherAlbum {
                album_id: 9,
                source: source(),
            },
            MusicImportOutcome::SkippedNonUtf8Path { path: source() },
        ];
        assert_eq!(
            vec![
                Some(7),
                Some(8),
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None
            ],
            outcomes
                .iter()
                .map(MusicImportOutcome::landed_album_id)
                .collect::<Vec<_>>(),
            "an imported file or a better copy names its album; every other outcome none",
        );
    }
}
