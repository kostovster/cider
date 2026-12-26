use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::num::NonZeroU32;
use std::path::Path;
use std::time::Duration;

use cider_core::{Album, MbId, Track, TrackMetadata};
use cider_metadata::{MetadataError, TrackListings};

use super::import::ResolvedFile;
use super::outcome::MusicImportOutcome;
use super::parse::{FilePlacement, MusicTags};
use crate::error::ImportError;
use crate::landing;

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

    // By the import's rule, but an unanswered listing judges nothing.
    async fn judge(&mut self, source: &dyn TrackListings, claim: OwnNumber<'file>) -> OwnLength {
        match claim.track.duration_ms {
            Some(track_ms) if !lands(claim.length, track_ms, &[]) => match self
                .lengths(source, claim, track_ms, Reading::Answered)
                .await
            {
                Ok(listed) if lands(claim.length, track_ms, &listed) => OwnLength::Lands,
                Ok(_unlisted) => OwnLength::Refused,
                Err(err) => OwnLength::Unanswered(err),
            },
            Some(_) | None => OwnLength::Lands,
        }
    }
}

/// The lengths a search states for the files of copies of one album, judged
/// before a download as the album import judges the files after it.
pub struct StatedLengths<'album> {
    source: &'album dyn TrackListings,
    album: &'album Album,
    tracks: &'album [Track],
    asked: Asked<'album>,
}

impl<'album> StatedLengths<'album> {
    /// The lengths of copies of `album`, which lists `tracks`, against the ones
    /// `source` lists.
    #[must_use]
    pub fn new(
        source: &'album dyn TrackListings,
        album: &'album Album,
        tracks: &'album [Track],
    ) -> Self {
        Self {
            source,
            album,
            tracks,
            asked: Asked::default(),
        }
    }

    /// Whether the album import is sure to refuse the file at `file`, its path
    /// from the album folder down, for `track` by its length, stated as
    /// `stated_secs` whole seconds. Never for a track that stores no length or
    /// a file whose name does not give the track's own number.
    ///
    /// # Errors
    /// The [`MetadataError`] of a listing the answer needs.
    pub async fn refuses(
        &mut self,
        track: &'album Track,
        file: &Path,
        stated_secs: NonZeroU32,
    ) -> Result<bool, MetadataError> {
        let stated_secs = u64::from(stated_secs.get());
        let mut refused = self.gives_own_number(track, file);
        // Whole seconds are stated, so the file is up to one shorter or longer;
        // if it can be near a listed length, one of the two ends is.
        for secs in [stated_secs - 1, stated_secs + 1] {
            if refused {
                let claim = OwnNumber {
                    length: Duration::from_secs(secs),
                    track,
                    release_group: self.album.mb_id.as_ref(),
                };
                refused = match self.asked.judge(self.source, claim).await {
                    OwnLength::Refused => true,
                    OwnLength::Lands => false,
                    OwnLength::Unanswered(err) => return Err(err),
                };
            }
        }
        Ok(refused)
    }

    fn gives_own_number(&self, track: &Track, file: &Path) -> bool {
        let untagged = MusicTags::default();
        let slot = FilePlacement::read(file, &landing::file_stem_lossy(file)).slot(
            &untagged,
            |disc, number| {
                self.tracks
                    .iter()
                    .any(|listed| (listed.disc_number, listed.track_number) == (disc, number))
            },
        );
        (slot.disc, slot.track) == (track.disc_number, Some(track.track_number))
    }
}

struct Far<'file> {
    index: usize,
    claim: OwnNumber<'file>,
    track_ms: i64,
    refusal: LengthRefusal,
}

// How a failed listing reads: the import judges without it unless MusicBrainz
// is busy, the re-judge of recorded files and a stated length not at all.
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

pub(super) async fn judged(source: &dyn TrackListings, claims: &[OwnNumber<'_>]) -> Vec<OwnLength> {
    let mut asked = Asked::default();
    let mut judged = Vec::with_capacity(claims.len());
    for claim in claims {
        judged.push(asked.judge(source, *claim).await);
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
    use std::collections::BTreeMap;
    use std::num::NonZeroU32;
    use std::path::Path;
    use std::time::Duration;

    use cider_core::{Album, MbId, ReleaseType, Track, TrackMetadata};
    use cider_metadata::MetadataError;
    use cider_test_support::fake_music_metadata::MusicCall;
    use cider_test_support::{FakeFailure, FakeMusicMetadataProvider};
    use proptest::prelude::*;

    use super::{StatedLengths, lands, lists_the_track, near};

    const PRODUCTION: &str = include_str!("../../tests/fixtures/own-number-lengths.txt");

    const RELEASE_GROUP: &str = "f22942a1-6f70-4f48-866e-238cb2308fbd";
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

    fn album() -> Album {
        Album {
            id: 1,
            artist_id: 1,
            mb_id: Some(mbid(RELEASE_GROUP)),
            title: "Hybrid Theory".to_owned(),
            release_type: ReleaseType::Album,
            released_at: None,
            monitored: true,
            cover_art_url: None,
        }
    }

    fn slot(disc_number: u16, track_number: u16) -> Track {
        Track {
            disc_number,
            track_number,
            ..track()
        }
    }

    fn listing(lengths_ms: &[i64]) -> FakeMusicMetadataProvider {
        FakeMusicMetadataProvider::new()
            .with_release_group_listings(
                &mbid(RELEASE_GROUP),
                lengths_ms
                    .iter()
                    .map(|length_ms| TrackMetadata {
                        duration_ms: Some(*length_ms),
                        ..listed(1, 1, "Papercut", Some(RECORDING))
                    })
                    .collect(),
            )
            .with_recording_listed_lengths(&mbid(RECORDING), Vec::new())
    }

    async fn refused(
        source: &FakeMusicMetadataProvider,
        track: &Track,
        file: &str,
        stated_secs: u32,
    ) -> Result<bool, MetadataError> {
        // An album of two discs of ten.
        let tracks: Vec<Track> = (1..=2)
            .flat_map(|disc| (1..=10).map(move |number| slot(disc, number)))
            .collect();
        StatedLengths::new(source, &album(), &tracks)
            .refuses(
                track,
                Path::new(file),
                NonZeroU32::new(stated_secs).expect("a stated length"),
            )
            .await
    }

    #[tokio::test]
    async fn a_stated_length_is_refused_once_no_second_beside_it_is_near_a_listed_one() {
        // The track stores 282.485 s and an edition lists 400 s.
        let source = listing(&[282_485, 400_000]);
        let mut verdicts = Vec::new();
        for secs in [271, 272, 293, 294, 388, 389, 411, 412] {
            let refused = refused(&source, &track(), "Album/01 - Papercut.flac", secs)
                .await
                .expect("the listings answer");
            verdicts.push((secs, refused));
        }
        assert_eq!(
            vec![
                (271, true),
                (272, false),
                (293, false),
                (294, true),
                (388, true),
                (389, false),
                (411, false),
                (412, true),
            ],
            verdicts,
            "ten seconds as the import allows, and one for the whole second stated",
        );
    }

    #[tokio::test]
    async fn only_a_name_giving_the_track_s_own_number_is_refused() {
        let source = listing(&[]);
        let mut read = Vec::new();
        for (track, file) in [
            (slot(1, 4), "Album/04 - Papercut.flac"),
            (slot(1, 4), "Album/1-04 Papercut.flac"),
            (slot(2, 4), "Album/2-04 Papercut.flac"),
            (slot(2, 4), "Album/Disc 2/04 - Papercut.flac"),
            (slot(2, 4), "CD2/04 - Papercut.flac"),
            (slot(2, 4), "Album/04 - Papercut.flac"),
            (slot(1, 4), "Album/Disc 2/04 - Papercut.flac"),
            (slot(1, 4), "Album/14 - Papercut.flac"),
            (slot(1, 4), "Album/Papercut.flac"),
        ] {
            let refused = refused(&source, &track, file, 100)
                .await
                .expect("the listings answer");
            read.push(refused);
        }
        assert_eq!(
            vec![true, true, true, true, true, false, false, false, false],
            read,
            "the number is read as the import reads the name, the disc folder's disc included",
        );
    }

    #[tokio::test]
    async fn musicbrainz_is_asked_only_for_a_length_the_stored_one_refuses() {
        let source = listing(&[]);
        let unstored = Track {
            duration_ms: None,
            ..track()
        };
        let file = "Album/01 - Papercut.flac";
        assert_eq!(
            [Some(false), Some(false)],
            [
                refused(&source, &track(), file, 285).await.ok(),
                refused(&source, &unstored, file, 100).await.ok(),
            ],
            "a length near the stored one and a track storing none are never refused",
        );
        assert_eq!(0, source.calls(MusicCall::ReleaseGroupListings));

        refused(&source, &track(), file, 100)
            .await
            .expect("the listings answer");
        assert_eq!(
            (1, 1),
            (
                source.calls(MusicCall::ReleaseGroupListings),
                source.calls(MusicCall::RecordingListedLengths),
            ),
            "both ends of a stated length are judged on one answer",
        );
    }

    #[tokio::test]
    async fn an_unanswered_listing_is_an_error_never_a_refusal() {
        for (call, failure) in [
            (MusicCall::ReleaseGroupListings, FakeFailure::RateLimited),
            (MusicCall::ReleaseGroupListings, FakeFailure::NotFound),
            (MusicCall::RecordingListedLengths, FakeFailure::RateLimited),
        ] {
            let source = listing(&[]).failing(call, failure);
            assert!(
                refused(&source, &track(), "Album/01 - Papercut.flac", 100)
                    .await
                    .is_err(),
                "{call:?}: nothing is judged",
            );
        }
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
