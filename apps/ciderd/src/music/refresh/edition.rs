//! Comparing an album's stored tracks with its standard edition, without I/O.

use cider_core::{MbId, Track, TrackMetadata};

/// What comparing an album's stored tracks with its standard edition found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Judgement<'stored> {
    /// The stored tracks no position of the standard edition is left for, in
    /// stored order; empty when every stored track has one.
    Extras(Vec<&'stored Track>),
    /// No stored track is on the standard edition: the stored tracklist is a
    /// different release, not a larger edition of this one, so nothing of it
    /// is an extra.
    Disjoint,
}

struct Song<'track> {
    recording: Option<&'track MbId>,
    title: &'track str,
}

impl<'track> Song<'track> {
    const fn of_track(track: &'track Track) -> Self {
        Self {
            recording: track.mb_id.as_ref(),
            title: track.title.as_str(),
        }
    }

    const fn of_listing(track: &'track TrackMetadata) -> Self {
        Self {
            recording: track.mb_id.as_ref(),
            title: track.title.as_str(),
        }
    }

    fn same_recording(&self, listed: &TrackMetadata) -> bool {
        self.recording.is_some() && self.recording == listed.mb_id.as_ref()
    }

    fn same_title(&self, listed: &TrackMetadata) -> bool {
        title_key(self.title) == title_key(&listed.title)
    }
}

/// Compare `stored` with the standard edition's `listed` tracks.
#[must_use]
pub fn judge<'stored>(stored: &'stored [Track], listed: &[TrackMetadata]) -> Judgement<'stored> {
    let songs: Vec<Song<'_>> = stored.iter().map(Song::of_track).collect();
    let extras: Vec<&Track> = stored
        .iter()
        .zip(unmatched(&songs, listed))
        .filter_map(|(track, extra)| extra.then_some(track))
        .collect();
    if extras.len() == stored.len() {
        Judgement::Disjoint
    } else {
        Judgement::Extras(extras)
    }
}

/// Whether each track of `edition` has no counterpart on the standard
/// edition `standard`, in `edition`'s order.
#[must_use]
pub fn extras_of(edition: &[&TrackMetadata], standard: &[TrackMetadata]) -> Vec<bool> {
    let songs: Vec<Song<'_>> = edition.iter().copied().map(Song::of_listing).collect();
    unmatched(&songs, standard)
}

/// The counterpart of each of `stored` among `slots`, an edition's tracks one
/// per slot, as its index in `slots`; each slot is the counterpart of one
/// stored track at most, the earlier in `stored` first.
#[must_use]
pub fn counterparts(stored: &[&Track], slots: &[&TrackMetadata]) -> Vec<Option<usize>> {
    let songs: Vec<Song<'_>> = stored.iter().copied().map(Song::of_track).collect();
    pair(&songs, slots)
}

fn unmatched(songs: &[Song<'_>], standard: &[TrackMetadata]) -> Vec<bool> {
    let slots: Vec<&TrackMetadata> = TrackMetadata::first_per_slot(standard).collect();
    pair(songs, &slots)
        .into_iter()
        .map(|counterpart| counterpart.is_none())
        .collect()
}

// Each slot is the counterpart of one song at most: a song carrying its
// recording first, then a song with its title among the slots left. A
// same-titled pair is one song under two recording ids far more often than two
// songs, so a title still counts, but only once.
fn pair(songs: &[Song<'_>], slots: &[&TrackMetadata]) -> Vec<Option<usize>> {
    let mut free: Vec<usize> = (0..slots.len()).collect();
    let by_recording: Vec<Option<usize>> = songs
        .iter()
        .map(|song| take(&mut free, slots, |listed| song.same_recording(listed)))
        .collect();
    songs
        .iter()
        .zip(by_recording)
        .map(|(song, found)| {
            found.or_else(|| take(&mut free, slots, |listed| song.same_title(listed)))
        })
        .collect()
}

fn take<F>(free: &mut Vec<usize>, slots: &[&TrackMetadata], mut matches: F) -> Option<usize>
where
    F: FnMut(&TrackMetadata) -> bool,
{
    free.iter()
        .position(|slot| slots.get(*slot).is_some_and(|listed| matches(listed)))
        .map(|position| free.remove(position))
}

fn title_key(title: &str) -> String {
    cider_core::clean_title(title).to_lowercase()
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use cider_core::{MbId, Track, TrackMetadata};

    use super::{Judgement, extras_of, judge};

    const REC_A: &str = "0f0b8e4c-2b44-4f4e-9f36-3f4d6a1f3b01";
    const REC_B: &str = "0f0b8e4c-2b44-4f4e-9f36-3f4d6a1f3b02";
    const REC_C: &str = "0f0b8e4c-2b44-4f4e-9f36-3f4d6a1f3b03";
    const REC_D: &str = "0f0b8e4c-2b44-4f4e-9f36-3f4d6a1f3b04";

    fn stored(id: i64, number: u16, recording: Option<&str>, title: &str) -> Track {
        Track {
            id,
            album_id: 1,
            mb_id: recording.map(|mb| MbId::try_from(mb).expect("mbid")),
            disc_number: 1,
            track_number: number,
            title: title.to_owned(),
            duration_ms: None,
        }
    }

    fn listed(number: u16, recording: Option<&str>, title: &str) -> TrackMetadata {
        TrackMetadata {
            mb_id: recording.map(|mb| MbId::try_from(mb).expect("mbid")),
            disc_number: 1,
            track_number: number,
            title: title.to_owned(),
            artist_credit: "Kid Loco".to_owned(),
            duration_ms: None,
        }
    }

    fn refs(tracks: &[TrackMetadata]) -> Vec<&TrackMetadata> {
        tracks.iter().collect()
    }

    fn ids(judgement: &Judgement<'_>) -> Option<Vec<i64>> {
        match judgement {
            Judgement::Extras(extras) => Some(extras.iter().map(|track| track.id).collect()),
            Judgement::Disjoint => None,
        }
    }

    #[test]
    fn a_track_on_no_listed_position_by_recording_or_title_is_an_extra() {
        let stored = [
            stored(1, 1, Some(REC_A), "Love Me Sweet"),
            stored(2, 2, Some(REC_B), "She Never Came Back"),
            stored(3, 3, Some(REC_C), "Bonus Remix"),
            stored(4, 4, None, "Hidden Outro"),
        ];
        let listed = [
            listed(1, Some(REC_A), "Love Me Sweet"),
            listed(2, Some(REC_B), "She Never Came Back"),
        ];

        assert_eq!(
            Some(vec![3, 4]),
            ids(&judge(&stored, &listed)),
            "the bonus remix and the unrecorded hidden outro are extras, in stored order",
        );
    }

    #[test]
    fn a_track_whose_title_is_listed_under_another_recording_takes_a_position_left() {
        let stored = [
            stored(1, 1, Some(REC_A), "Love Me Sweet"),
            stored(2, 2, Some(REC_C), "She Never Came Back!"),
            stored(3, 9, None, "love me sweet"),
        ];
        let listed = [
            listed(1, Some(REC_A), "Love Me Sweet"),
            listed(2, Some(REC_D), "She Never Came Back"),
        ];

        assert_eq!(
            Some(vec![3]),
            ids(&judge(&stored, &listed)),
            "She Never Came Back takes its listed position by title under another recording; \
             the unrecorded love me sweet finds Love Me Sweet's position taken by its recording",
        );
    }

    #[test]
    fn a_repeated_title_stored_first_cedes_the_position_to_the_listed_recording() {
        let standard = [
            listed(1, Some(REC_A), "Devil"),
            listed(7, Some(REC_B), "Smoke"),
        ];
        let stored = [
            stored(1, 1, Some(REC_A), "Devil"),
            stored(2, 8, Some(REC_C), "Smoke"),
            stored(3, 7, Some(REC_B), "Smoke"),
        ];

        assert_eq!(
            Some(vec![2]),
            ids(&judge(&stored, &standard)),
            "the stored Smoke carrying the listed recording takes the one Smoke position; the \
             bonus Smoke stored before it is an extra",
        );
    }

    #[test]
    fn unrecorded_repeats_of_a_title_give_its_position_to_the_first_stored() {
        let standard = [
            listed(1, Some(REC_A), "Devil"),
            listed(7, Some(REC_B), "Smoke"),
        ];
        let stored = [
            stored(1, 1, None, "Devil"),
            stored(2, 7, None, "Smoke"),
            stored(3, 8, None, "Smoke"),
        ];

        assert_eq!(
            Some(vec![3]),
            ids(&judge(&stored, &standard)),
            "with no recording on either, the first stored Smoke takes the one Smoke position \
             and the second is an extra",
        );
    }

    #[test]
    fn a_slot_the_standard_edition_lists_twice_is_one_position_for_stored_tracks() {
        let stored = [stored(1, 1, None, "Free"), stored(2, 2, None, "Free")];
        let standard = [listed(1, None, "Free"), listed(1, None, "Free")];

        assert_eq!(
            Some(vec![2]),
            ids(&judge(&stored, &standard)),
            "the second listing of slot 1-1 is no second position for a second stored Free",
        );
    }

    #[test]
    fn a_slot_the_standard_edition_lists_twice_is_one_position_for_an_editions_tracks() {
        let edition = [listed(1, None, "Free"), listed(2, None, "Free")];
        let standard = [listed(1, None, "Free"), listed(1, None, "Free")];

        assert_eq!(
            vec![false, true],
            extras_of(&refs(&edition), &standard),
            "the second listing of slot 1-1 is no counterpart for the edition's second Free",
        );
    }

    #[test]
    fn a_track_whose_recording_is_listed_under_another_title_is_on_the_edition() {
        let stored = [
            stored(1, 1, Some(REC_A), "Love Me Sweet (Album Version)"),
            stored(2, 2, Some(REC_B), "Extra"),
        ];
        let listed = [listed(1, Some(REC_A), "Love Me Sweet")];

        assert_eq!(
            Some(vec![2]),
            ids(&judge(&stored, &listed)),
            "a listed recording keeps its track under another title; only the unlisted one \
             is an extra",
        );
    }

    #[test]
    fn a_repeated_title_on_a_bonus_disc_is_an_extra() {
        let home_standard = [
            listed(7, Some(REC_A), "Smoke"),
            listed(1, Some(REC_B), "Devil"),
        ];
        let home_collector = [
            listed(1, Some(REC_B), "Devil"),
            listed(7, Some(REC_A), "Smoke"),
            listed(8, Some(REC_C), "Smoke"),
            listed(9, Some(REC_D), "Devil (20syl remix)"),
        ];
        let older_standard = [
            listed(4, Some(REC_A), "Coward"),
            listed(5, Some(REC_B), "Trapped"),
        ];
        let older_deluxe = [
            listed(4, Some(REC_A), "Coward"),
            listed(5, Some(REC_B), "Trapped"),
            listed(19, Some(REC_C), "Coward"),
            listed(20, Some(REC_D), "Trapped"),
            listed(22, None, "Coward"),
        ];

        assert_eq!(
            (
                vec![false, false, true, true],
                vec![false, false, true, true, true],
                vec![false, true],
            ),
            (
                extras_of(&refs(&home_collector), &home_standard),
                extras_of(&refs(&older_deluxe), &older_standard),
                extras_of(
                    &refs(&[listed(1, None, "Free"), listed(2, None, "Free")]),
                    &[listed(1, Some(REC_A), "Free")],
                ),
            ),
            "each standard position is the counterpart of one track: a second Smoke, Coward \
             or Trapped under another recording, or none, is an extra",
        );
    }

    #[test]
    fn a_stored_tracklist_sharing_no_track_with_the_edition_is_disjoint() {
        let stored = [
            stored(1, 1, Some(REC_A), "Alpha"),
            stored(2, 2, None, "Beta"),
        ];
        let listed = [
            listed(1, Some(REC_C), "Gamma"),
            listed(2, Some(REC_D), "Delta"),
        ];

        assert_eq!(
            None,
            ids(&judge(&stored, &listed)),
            "a stored tracklist sharing no recording or title with the edition is disjoint",
        );
    }
}
