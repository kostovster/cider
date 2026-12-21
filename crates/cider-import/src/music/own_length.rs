use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::path::Path;
use std::time::Duration;

use cider_core::{MbId, Track, TrackMetadata};
use cider_metadata::{MetadataError, TrackListings};

use super::{MusicImportOutcome, ResolvedFile};
use crate::error::ImportError;

const OWN_NUMBER_TOLERANCE: Duration = Duration::from_secs(10);

/// Where the import of a grabbed download reads the lengths MusicBrainz lists
/// for a track whose stored length a file it claims, at its own number or as
/// an item, is far from.
#[derive(Clone, Copy)]
pub enum Listings<'source> {
    /// Ask `source`.
    Ask(&'source dyn TrackListings),
    /// Judge on the stored length alone.
    StoredOnly,
}

pub(super) struct LengthRefusal {
    album_id: i64,
    track_id: i64,
    file_ms: i64,
    track_ms: i64,
}

impl LengthRefusal {
    pub(super) fn outcome(self, source: &Path) -> MusicImportOutcome {
        MusicImportOutcome::LengthRefused {
            album_id: self.album_id,
            track_id: self.track_id,
            source: source.display().to_string(),
            file_ms: self.file_ms,
            track_ms: self.track_ms,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct OwnNumber<'file> {
    pub length: Duration,
    pub track: &'file Track,
    pub release_group: Option<&'file MbId>,
}

#[derive(Debug)]
pub(super) enum OwnLength {
    Lands,
    Refused,
    Unanswered(MetadataError),
}

// The listings asked once per pass, each kept only once answered.
#[derive(Default)]
pub(super) struct Asked<'file> {
    groups: BTreeMap<&'file str, Vec<TrackMetadata>>,
    recordings: BTreeMap<&'file str, Vec<i64>>,
}

impl<'file> Asked<'file> {
    pub(super) async fn recording_lengths(
        &mut self,
        source: &dyn TrackListings,
        recording: &'file MbId,
    ) -> Result<&[i64], MetadataError> {
        self.listed_for(source, recording, Reading::Import).await
    }

    async fn lengths(
        &mut self,
        source: &dyn TrackListings,
        claim: OwnNumber<'file>,
        track_ms: i64,
        reading: Reading,
    ) -> Result<Vec<i64>, MetadataError> {
        let mut lengths = Vec::new();
        if let Some(group) = claim.release_group {
            let tracks = match self.groups.entry(group.as_str()) {
                Entry::Occupied(entry) => entry.into_mut(),
                Entry::Vacant(entry) => entry.insert(reading.take(
                    source.release_group_listings(group).await,
                    group,
                    "release group",
                )?),
            };
            lengths.extend(
                tracks
                    .iter()
                    .filter(|listing| lists_the_track(listing, claim.track))
                    .filter_map(|listing| listing.duration_ms),
            );
        }
        // The recording costs a request of its own, asked only when its album's
        // releases leave the file refused.
        if let (false, Some(recording)) = (
            lands(claim.length, track_ms, &lengths),
            claim.track.mb_id.as_ref(),
        ) {
            lengths.extend(self.listed_for(source, recording, reading).await?);
        }
        Ok(lengths)
    }

    async fn listed_for(
        &mut self,
        source: &dyn TrackListings,
        recording: &'file MbId,
        reading: Reading,
    ) -> Result<&[i64], MetadataError> {
        let listed = match self.recordings.entry(recording.as_str()) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry.insert(reading.take(
                source.recording_listed_lengths(recording).await,
                recording,
                "recording",
            )?),
        };
        Ok(listed.as_slice())
    }
}

struct Far<'file> {
    index: usize,
    claim: OwnNumber<'file>,
    track_ms: i64,
    refusal: LengthRefusal,
}

// How a failed listing reads: the import judges without it unless MusicBrainz
// is busy, the re-judge of recorded files not at all.
#[derive(Debug, Clone, Copy)]
enum Reading {
    Import,
    Answered,
}

impl Reading {
    fn take<T>(
        self,
        answer: Result<T, MetadataError>,
        id: &MbId,
        what: &'static str,
    ) -> Result<T, MetadataError>
    where
        T: Default,
    {
        match (self, answer) {
            (_, Ok(listed)) => Ok(listed),
            (Self::Answered, Err(err)) => Err(err),
            (Self::Import, Err(err)) if err.is_retryable() => Err(err),
            // The provider keeps either for the day and warned of an unreadable answer when it read it.
            (Self::Import, Err(MetadataError::NotFound | MetadataError::Malformed { .. })) => {
                Ok(T::default())
            }
            (Self::Import, Err(err)) => {
                tracing::warn!(
                    id = %id,
                    listing = what,
                    error = %err,
                    "music import judged a file's length without the lengths MusicBrainz could not list",
                );
                Ok(T::default())
            }
        }
    }
}

pub(super) async fn refused(
    files: &[ResolvedFile],
    listings: Listings<'_>,
) -> Result<BTreeMap<usize, LengthRefusal>, ImportError> {
    let far: Vec<Far<'_>> = files
        .iter()
        .enumerate()
        .filter_map(|(index, file)| far_from_stored(index, file))
        .collect();
    let mut refused = BTreeMap::new();
    let mut asked = Asked::default();
    for file in far {
        let listed = match listings {
            Listings::StoredOnly => Vec::new(),
            Listings::Ask(source) => asked
                .lengths(source, file.claim, file.track_ms, Reading::Import)
                .await
                .map_err(ImportError::Metadata)?,
        };
        if !lands(file.claim.length, file.track_ms, &listed) {
            refused.insert(file.index, file.refusal);
        }
    }
    Ok(refused)
}

// By the import's rule, but an unanswered listing judges nothing.
pub(super) async fn judged(source: &dyn TrackListings, claims: &[OwnNumber<'_>]) -> Vec<OwnLength> {
    let mut asked = Asked::default();
    let mut judged = Vec::with_capacity(claims.len());
    for claim in claims {
        let verdict = match claim.track.duration_ms {
            Some(track_ms) if !lands(claim.length, track_ms, &[]) => match asked
                .lengths(source, *claim, track_ms, Reading::Answered)
                .await
            {
                Ok(listed) if lands(claim.length, track_ms, &listed) => OwnLength::Lands,
                Ok(_unlisted) => OwnLength::Refused,
                Err(err) => OwnLength::Unanswered(err),
            },
            Some(_) | None => OwnLength::Lands,
        };
        judged.push(verdict);
    }
    judged
}

// No negative length is near.
pub(super) fn near_any(file: Duration, listed_ms: &[i64], tolerance: Duration) -> bool {
    listed_ms.iter().any(|&listed_ms| {
        u64::try_from(listed_ms)
            .is_ok_and(|ms| file.abs_diff(Duration::from_millis(ms)) <= tolerance)
    })
}

fn far_from_stored(index: usize, file: &ResolvedFile) -> Option<Far<'_>> {
    let found = file
        .slot
        .as_ref()
        .filter(|found| found.slot.at_own_number())?;
    let length = file.tags.duration?;
    let file_ms = file.tags.length_ms()?;
    let track = &found.slot.track;
    let track_ms = track.duration_ms?;
    (!lands(length, track_ms, &[])).then_some(Far {
        index,
        claim: OwnNumber {
            length,
            track,
            release_group: found.album.mb_id.as_ref(),
        },
        track_ms,
        refusal: LengthRefusal {
            album_id: found.album.id,
            track_id: track.id,
            file_ms,
            track_ms,
        },
    })
}

// Another recording at the track's disc and number under its title counts too:
// an edition often lists its own master of the song as a recording of its own.
fn lists_the_track(listing: &TrackMetadata, track: &Track) -> bool {
    let same_recording = listing.mb_id.is_some() && listing.mb_id == track.mb_id;
    let same_slot = listing.disc_number == track.disc_number
        && listing.track_number == track.track_number
        && cider_core::normalise_for_match(&listing.title)
            == cider_core::normalise_for_match(&track.title);
    same_recording || same_slot
}

fn lands(file: Duration, stored_ms: i64, listed_ms: &[i64]) -> bool {
    near(file, stored_ms) || near_any(file, listed_ms, OWN_NUMBER_TOLERANCE)
}

fn near(file: Duration, listed_ms: i64) -> bool {
    near_any(file, &[listed_ms], OWN_NUMBER_TOLERANCE)
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::collections::BTreeMap;
    use std::time::Duration;

    use cider_core::{MbId, Track, TrackMetadata};
    use proptest::prelude::*;

    use super::{lands, lists_the_track, near};

    const PRODUCTION: &str = include_str!("../../tests/fixtures/own-number-lengths.txt");

    const RECORDING: &str = "297d21b5-dac3-421b-9add-bd26d5736e05";
    const OTHER_RECORDING: &str = "9aa621e1-46f2-4c91-8111-741583985612";

    fn mbid(raw: &str) -> MbId {
        MbId::try_from(raw).expect("fixture mbid")
    }

    fn track() -> Track {
        Track {
            id: 1,
            album_id: 1,
            mb_id: Some(mbid(RECORDING)),
            disc_number: 1,
            track_number: 1,
            title: "Papercut".to_owned(),
            duration_ms: Some(282_485),
        }
    }

    fn listed(disc: u16, number: u16, title: &str, recording: Option<&str>) -> TrackMetadata {
        TrackMetadata {
            mb_id: recording.map(mbid),
            disc_number: disc,
            track_number: number,
            title: title.to_owned(),
            artist_credit: "Linkin Park".to_owned(),
            duration_ms: Some(185_000),
        }
    }

    #[test]
    fn a_length_within_ten_seconds_inclusive_is_near() {
        let file = Duration::from_millis(184_200);
        assert_eq!(
            [true, true, true, false, false, false],
            [
                near(file, 184_200),
                near(file, 194_200),
                near(file, 174_200),
                near(file, 194_201),
                near(file, 174_199),
                near(file, -1),
            ],
            "10 s either way is near, a millisecond more is not, and no negative length is",
        );
    }

    #[test]
    fn a_listing_names_the_track_by_its_recording_or_its_slot_and_title() {
        let track = track();
        assert_eq!(
            [true, true, true, false, false, false],
            [
                lists_the_track(&listed(1, 1, "Papercut", Some(RECORDING)), &track),
                lists_the_track(&listed(2, 7, "Papercut (Live)", Some(RECORDING)), &track),
                lists_the_track(&listed(1, 1, "papercut", Some(OTHER_RECORDING)), &track),
                lists_the_track(&listed(1, 2, "Papercut", Some(OTHER_RECORDING)), &track),
                lists_the_track(&listed(1, 1, "One Step Closer", None), &track),
                lists_the_track(&listed(2, 1, "Papercut", None), &track),
            ],
            "the track's recording anywhere, or its disc and number with its title as written",
        );
    }

    #[test]
    fn the_production_cases_refuse_every_wrong_recording() {
        let mut verdicts = BTreeMap::<(&str, bool), usize>::new();
        for line in PRODUCTION
            .lines()
            .filter(|line| !line.starts_with('#') && !line.is_empty())
        {
            let fields: Vec<&str> = line.split(' ').collect();
            let [class, stored, file, listed @ ..] = fields.as_slice() else {
                panic!("a case is a class and three lengths at least: {line}");
            };
            let number = |field: &str| field.parse::<i64>().expect("a length in milliseconds");
            let listed: Vec<i64> = listed.iter().map(|field| number(field)).collect();
            let file = Duration::from_millis(
                u64::try_from(number(file)).expect("a non-negative file length"),
            );
            *verdicts
                .entry((class, lands(file, number(stored), &listed)))
                .or_default() += 1;
        }
        assert_eq!(
            BTreeMap::from([
                (("A", false), 41),
                (("B", false), 4),
                (("B", true), 12),
                (("C", false), 29),
                (("C", true), 1),
            ]),
            verdicts,
            "every wrong recording refused, 12 of the 16 right copies kept and 29 of the 30 \
             unclassified refused",
        );
    }

    proptest! {
        #[test]
        fn a_file_near_its_stored_length_lands_whatever_is_listed(
            stored in 0_i64..10_000_000,
            offset in -10_000_i64..=10_000,
            listed in proptest::collection::vec(0_i64..10_000_000, 0..8),
        ) {
            let file = Duration::from_millis(
                u64::try_from((stored + offset).max(0)).expect("a non-negative length"),
            );
            prop_assume!(near(file, stored));
            prop_assert!(lands(file, stored, &listed));
        }

        #[test]
        fn another_listing_never_turns_a_landing_into_a_refusal(
            file_ms in 0_u64..10_000_000,
            stored in 0_i64..10_000_000,
            listed in proptest::collection::vec(0_i64..10_000_000, 0..8),
            more in 0_i64..10_000_000,
        ) {
            let file = Duration::from_millis(file_ms);
            let wider: Vec<i64> = listed.iter().copied().chain([more]).collect();
            prop_assert!(!lands(file, stored, &listed) || lands(file, stored, &wider));
        }
    }
}
