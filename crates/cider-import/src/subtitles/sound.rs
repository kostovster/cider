//! The sound of a video and the pieces it is heard in.

use std::iter;
use std::ops::{Range, RangeInclusive};
use std::time::Duration;

use bytes::Bytes;
use cider_models::Spoken;

// At 48 kbit/s and 16 kHz every frame has this size and this length.
const FRAME_BYTES: usize = 216;
const FRAME_MILLIS: usize = 36;

const MILLIS_A_SECOND: usize = 1_000;
const PERCENT: usize = 100;

// On a longer sound a listening model gets stuck or loses its clock.
const LONGEST_MILLIS: usize = 110 * MILLIS_A_SECOND;
const LONGEST: usize = LONGEST_MILLIS / FRAME_MILLIS;
const EARLIEST_CUT: usize = LONGEST_MILLIS * 45 / PERCENT / FRAME_MILLIS;
// A hosted service refuses a sound of next to nothing.
const LEAST_LAST: usize = (10 * MILLIS_A_SECOND).div_ceil(FRAME_MILLIS);
const TOO_SHORT_TO_CUT: usize = 15 * MILLIS_A_SECOND / FRAME_MILLIS;
// A piece cut in two keeps this part of itself on either side of the cut.
const EDGE_PART: usize = 4;

/// The sound of a video, an MP3 that can be cut between any two frames, with
/// its pauses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sound {
    mp3: Bytes,
    // The frame in the middle of each.
    pauses: Vec<usize>,
}

impl Sound {
    // The frames of `mp3` have one size and stand alone; each pause is told by its middle.
    pub(super) fn new(mp3: Bytes, pauses: &[Duration]) -> Self {
        let pauses = pauses
            .iter()
            .filter_map(|middle| usize::try_from(middle.as_millis()).ok())
            .map(|millis| millis / FRAME_MILLIS)
            .collect();
        Self { mp3, pauses }
    }

    /// The whole of it in pieces, the first one first; none for a sound of
    /// nothing.
    ///
    /// Each lasts at most 110 seconds and ends in the last pause after its
    /// first 50, where there is one. None is shorter than ten seconds but one
    /// that is the whole sound.
    #[must_use]
    pub fn pieces(&self) -> Vec<Piece<'_>> {
        iter::successors(self.piece_from(0), |piece| {
            self.piece_from(piece.frames.end)
        })
        .collect()
    }

    fn piece_from(&self, start: usize) -> Option<Piece<'_>> {
        let film_end = self.mp3.len() / FRAME_BYTES;
        let end = if film_end - start <= LONGEST {
            film_end
        } else {
            let latest = (start + LONGEST).min(film_end - LEAST_LAST);
            self.pauses_within(start + EARLIEST_CUT..=latest)
                .max()
                .unwrap_or(latest)
        };
        (start < end).then_some(Piece {
            sound: self,
            frames: start..end,
        })
    }

    fn pauses_within(
        &self,
        frames: RangeInclusive<usize>,
    ) -> impl Iterator<Item = usize> + use<'_> {
        self.pauses
            .iter()
            .copied()
            .filter(move |pause| frames.contains(pause))
    }
}

/// A stretch of a [`Sound`], short enough for a listening model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Piece<'sound> {
    sound: &'sound Sound,
    frames: Range<usize>,
}

impl Piece<'_> {
    /// An MP3 of the piece alone, without a copy of its bytes.
    #[must_use]
    pub fn mp3(&self) -> Bytes {
        let Range { start, end } = self.frames;
        self.sound.mp3.slice(start * FRAME_BYTES..end * FRAME_BYTES)
    }

    pub(super) const fn length(&self) -> Duration {
        time_of(self.frames.end - self.frames.start)
    }

    // Cut at the pause nearest its middle; `None` for a piece too short to cut.
    pub(super) fn halves(&self) -> Option<[Self; 2]> {
        let Range { start, end } = self.frames;
        let length = end - start;
        (TOO_SHORT_TO_CUT < length).then(|| {
            let (middle, edge) = (start + length / 2, length / EDGE_PART);
            let cut = self
                .sound
                .pauses_within(start + edge..=end - edge)
                .min_by_key(|pause| pause.abs_diff(middle))
                .unwrap_or(middle);
            [start..cut, cut..end].map(|frames| Self { frames, ..*self })
        })
    }

    // `answer`, whose times count from the start of the piece, at the times of the film; no line ends after the piece.
    pub(super) fn at_film_times(&self, answer: Vec<Spoken>) -> Vec<Spoken> {
        let (start, end) = (time_of(self.frames.start), time_of(self.frames.end));
        answer
            .into_iter()
            // A server can name any time, so the sum may pass the last there is.
            .map(|line| Spoken {
                from: start.saturating_add(line.from),
                until: start.saturating_add(line.until).min(end),
                ..line
            })
            .collect()
    }
}

// allow-reason: a count of frames only widens here, and `u64` has no `From<usize>`.
#[allow(clippy::as_conversions)]
const fn time_of(frames: usize) -> Duration {
    Duration::from_millis((frames * FRAME_MILLIS) as u64)
}

#[cfg(test)]
mod test;
