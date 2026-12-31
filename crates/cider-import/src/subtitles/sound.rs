//! The sound of a video.

use std::time::Duration;

use bytes::Bytes;

// At 48 kbit/s and 16 kHz every frame lasts so long.
const FRAME_MILLIS: usize = 36;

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

    /// The whole of it.
    #[must_use]
    pub const fn mp3(&self) -> &Bytes {
        &self.mp3
    }
}
