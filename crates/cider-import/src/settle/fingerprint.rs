//! Chromaprint fingerprints of the start of an audio file's sound.
//!
//! They compare two copies of a recording whatever their container, encoding,
//! rate or tags.

// The fingerprinter is adapted from rusty-chromaprint 0.3.0
// (https://github.com/darksv/rusty-chromaprint, commit 97d67dfed028), a Rust
// port of Chromaprint (https://github.com/acoustid/chromaprint): its frame
// layout, chroma bands, chroma filter, classifier table and item coding are
// Chromaprint's default algorithm. The resampler is cider's own; Chromaprint's
// FFmpeg-derived resampler is LGPL and is not used.
//
// MIT License
//
// Copyright (c) the rusty-chromaprint contributors
// Copyright (C) 2010-2016 Lukas Lalinsky
//
// Permission is hereby granted, free of charge, to any person obtaining a copy
// of this software and associated documentation files (the "Software"), to deal
// in the Software without restriction, including without limitation the rights
// to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
// copies of the Software, and to permit persons to whom the Software is
// furnished to do so, subject to the following conditions:
//
// The above copyright notice and this permission notice shall be included in
// all copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
// IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
// FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
// AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
// LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
// OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
// SOFTWARE.

use std::collections::{BTreeMap, VecDeque};
use std::f64::consts::{PI, TAU};
use std::ffi::OsStr;
use std::io::{self, Write};
use std::ops::{ControlFlow, Range};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use cider_common::redact;
use rustfft::num_complex::Complex64;
use rustfft::{Fft, FftPlanner};
use symphonia::core::audio::GenericAudioBufferRef;
use symphonia::core::codecs::CodecParameters;
use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, TrackType};
use symphonia::core::io::{MediaSource, MediaSourceStream, MediaSourceStreamOptions};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::packet::Packet;
use symphonia::core::units::Timestamp;

use super::child::Failure as ChildFailure;
use super::watched::WatchedFile;
use super::{AUDIO_LENGTH_BAR, Heard, SlotCopy};
use crate::fs::{self, FileOpError};

pub use super::child::Program;

/// The `ciderd` subcommand a fingerprint's child process runs, as
/// `fingerprint --span-ms <milliseconds> -- <file>`.
pub const SUBCOMMAND: &str = "fingerprint";

/// The long flag, without its dashes, naming [`SUBCOMMAND`]'s span.
pub const SPAN_FLAG: &str = "span-ms";

// A file longer than this is never printed, so its whole audio is never
// compared.
const LONGEST: Duration = Duration::from_mins(15);
const SAME_BIT_ERROR_RATE: f64 = 0.12;
// The share of the shorter print's items the best alignment must cover.
const COVERED_SHARE: f64 = 0.95;
// How much further than the lengths' difference the alignment searches.
const OFFSET_SLACK: Duration = Duration::from_secs(10);
// The least audio a relation compares; a shorter file is compared whole.
const MIN_COMPARED: Duration = Duration::from_secs(30);
const WIRE_MAGIC: [u8; 4] = *b"CFP1";
const ITEM_BYTES: usize = size_of::<u32>();
const SAMPLE_RATE: u32 = 11_025;
const MIN_SOURCE_RATE: u32 = 8_000;
const MAX_SOURCE_RATE: u32 = 192_000;
// A packet holds at least one frame, so this bounds the decode of any file
// whatever its packet layout; real files reach a span long before it.
const MAX_PACKETS: u32 = 1 << 20;
const FRAME_SIZE: usize = 4096;
const FRAME_STEP: usize = FRAME_SIZE / 3;
const PENDING_CAPACITY: usize = 2 * FRAME_SIZE;
const ITEM: Duration = match Duration::from_secs(widen(FRAME_STEP)).checked_div(SAMPLE_RATE) {
    Some(item) => item,
    None => Duration::ZERO,
};
const _: () = assert!(
    !ITEM.is_zero(),
    "an item lasts one step at the fingerprint rate"
);
const HAMMING: [f64; 2] = [0.54, 0.46];
const MIN_FREQ: f64 = 28.0;
const MAX_FREQ: f64 = 3520.0;
const LOWEST_A: f64 = 27.5;
const BANDS: usize = 12;
const ZERO_SUMS: [f64; BANDS + 1] = [0.0; BANDS + 1];
const CHROMA_FILTER: [f64; 5] = [0.25, 0.75, 1.0, 0.75, 0.25];
const SILENT_NORM: f64 = 0.01;
// Gray-coded levels: neighbouring levels differ in one bit.
const GRAY: [u32; 4] = [0, 1, 3, 2];
const BITS_PER_CLASSIFIER: u32 = 2;
const ZERO_CROSSINGS: f64 = 8.0;
const ROLLOFF: f64 = 0.9;
const NYQUIST: f64 = 0.5;
// A sinc kernel reaches as far on both sides of its centre.
const SIDES: usize = 2;
const PHASES: usize = 128;
const BLACKMAN: [f64; 3] = [0.42, 0.5, 0.08];
#[rustfmt::skip]
const CLASSIFIERS: [Classifier; 16] = [
    Classifier::new(Shape::Whole,      4,  3, 15, [1.982_15, 2.358_17, 2.635_23]),
    Classifier::new(Shape::BandMiddle, 4,  6, 15, [-1.038_09, -0.651_211, -0.282_167]),
    Classifier::new(Shape::BandHalves, 0,  4, 16, [-0.298_702, 0.119_262, 0.558_497]),
    Classifier::new(Shape::Diagonals,  8,  2, 12, [-0.105_439, 0.015_394_6, 0.135_898]),
    Classifier::new(Shape::Diagonals,  4,  4, 8,  [-0.142_891, 0.025_873_6, 0.200_632]),
    Classifier::new(Shape::BandMiddle, 0,  3, 5,  [-0.826_319, -0.590_612, -0.368_214]),
    Classifier::new(Shape::BandHalves, 2,  2, 9,  [-0.557_409, -0.233_035, 0.053_452_5]),
    Classifier::new(Shape::TimeHalves, 7,  3, 4,  [-0.064_682_6, 0.006_204_76, 0.078_484_7]),
    Classifier::new(Shape::TimeHalves, 6,  2, 16, [-0.192_387, -0.029_699, 0.215_855]),
    Classifier::new(Shape::TimeHalves, 1,  3, 2,  [-0.039_781_8, -0.005_680_76, 0.029_202_6]),
    Classifier::new(Shape::TimeMiddle, 10, 1, 15, [-0.538_23, -0.369_934, -0.190_235]),
    Classifier::new(Shape::Diagonals,  6,  2, 10, [-0.124_877, 0.029_648_3, 0.139_239]),
    Classifier::new(Shape::TimeHalves, 1,  1, 14, [-0.101_475, 0.022_561_7, 0.231_971]),
    Classifier::new(Shape::Diagonals,  5,  6, 4,  [-0.079_991_5, -0.007_296_16, 0.063_262]),
    Classifier::new(Shape::BandHalves, 9,  2, 12, [-0.272_556, 0.019_424, 0.302_559]),
    Classifier::new(Shape::Diagonals,  4,  2, 14, [-0.164_292, -0.032_118_8, 0.084_633_9]),
];
const WIDEST: usize = {
    let mut widest = 0;
    let mut at = 0;
    while at < CLASSIFIERS.len() {
        if widest < CLASSIFIERS[at].width {
            widest = CLASSIFIERS[at].width;
        }
        at += 1;
    }
    widest
};
// The steps of audio before the first item's own: the rest of its frame, and
// the rows the chroma filter and the widest classifier read first.
const LEAD_STEPS: usize = (FRAME_SIZE / FRAME_STEP - 1) + (CHROMA_FILTER.len() - 1) + (WIDEST - 1);

/// The fingerprint of the start of an audio file's sound: one 32-bit item per
/// step of 1365 samples at 11025 Hz, never empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fingerprint {
    items: Vec<u32>,
}

impl Fingerprint {
    /// The length of the audio the fingerprint was taken from, short of it by
    /// less than one step.
    pub fn covers(&self) -> Duration {
        // A Vec holds fewer than isize::MAX items, whose steps fit a Duration.
        ITEM.mul_f64(to_f64(self.items.len() + LEAD_STEPS))
    }

    /// The share of bits that differ when `other`'s first item lies on this
    /// fingerprint's item `shift`, over the items both cover; `None` when they
    /// share no item.
    pub fn bit_error_rate_at(&self, other: &Self, shift: usize) -> Option<f64> {
        let shared = self.items.get(shift..).unwrap_or_default();
        let differing: u32 = shared
            .iter()
            .zip(&other.items)
            .map(|(mine, theirs)| (mine ^ theirs).count_ones())
            .sum();
        let compared = shared.len().min(other.items.len());
        (0 < compared).then(|| f64::from(differing) / (to_f64(compared) * f64::from(u32::BITS)))
    }

    // The lowest bit error rate of the shifts up to `reach` at which `other`
    // lies on this print over at least `covered` items.
    fn closest(&self, other: &Self, reach: usize, covered: usize) -> Option<f64> {
        (0..=reach)
            .filter(|shift| {
                covered
                    <= self
                        .items
                        .len()
                        .saturating_sub(*shift)
                        .min(other.items.len())
            })
            .filter_map(|shift| self.bit_error_rate_at(other, shift))
            .min_by(f64::total_cmp)
    }

    fn from_wire(output: &[u8]) -> Result<Option<Self>, ChildFailure> {
        match output
            .strip_prefix(&WIRE_MAGIC)
            .map(<[u8]>::as_chunks::<ITEM_BYTES>)
        {
            None if output.is_empty() => Ok(None),
            Some((items, [])) if !items.is_empty() => Ok(Some(Self {
                items: items.iter().copied().map(u32::from_le_bytes).collect(),
            })),
            _ => Err(ChildFailure::Malformed),
        }
    }

    fn to_wire(&self) -> Vec<u8> {
        WIRE_MAGIC
            .into_iter()
            .chain(self.items.iter().flat_map(|item| item.to_le_bytes()))
            .collect()
    }
}

/// Why a file's fingerprint was not answered.
#[derive(Debug, thiserror::Error)]
pub enum AnswerError {
    #[error("the audio file did not open")]
    Open(#[source] io::Error),
    #[error("the audio file did not read")]
    Read(#[source] io::Error),
    #[error("the audio's decode did not complete")]
    Decode(#[from] FileOpError),
    #[error("the fingerprint did not write")]
    Write(#[source] io::Error),
}

// The fingerprints one settle takes through its program, each file's at most
// once.
pub(crate) struct Listener<'program> {
    program: &'program Program,
    prints: BTreeMap<PathBuf, Option<Fingerprint>>,
}

impl<'program> Listener<'program> {
    pub(crate) const fn new(program: &'program Program) -> Self {
        Self {
            program,
            prints: BTreeMap::new(),
        }
    }

    // `None` when either length is unknown or past `LONGEST`, either file
    // gives no fingerprint, or their prints do not agree.
    pub(crate) async fn hear(&mut self, copy: &SlotCopy, other: &SlotCopy) -> Option<Heard> {
        let (length, other_length) = copy
            .length
            .zip(other.length)
            .filter(|(length, other_length)| *length <= LONGEST && *other_length <= LONGEST)?;
        for path in [&copy.path, &other.path] {
            if !self.prints.contains_key(path) {
                let print = of(self.program, path, LONGEST).await;
                self.prints.insert(path.clone(), print);
            }
        }
        let print = self.prints.get(&copy.path)?.as_ref()?;
        let other_print = self.prints.get(&other.path)?.as_ref()?;
        Stated { print, length }.heard_against(Stated {
            print: other_print,
            length: other_length,
        })
    }
}

// A print and the length its file's tags state.
#[derive(Debug, Clone, Copy)]
struct Stated<'print> {
    print: &'print Fingerprint,
    length: Duration,
}

impl Stated<'_> {
    // Read from `self`. The coverage counts the items the shorter file's
    // stated length holds, never its print's, so a print shorter than its file
    // cannot pass for the whole.
    fn heard_against(self, other: Self) -> Option<Heard> {
        if !self.is_covered() || !other.is_covered() {
            return None;
        }
        let (longer, shorter) = if other.length <= self.length {
            (self, other)
        } else {
            (other, self)
        };
        let gap = self.length.abs_diff(other.length);
        let reach =
            floor_to_usize(((gap + OFFSET_SLACK).as_secs_f64() / ITEM.as_secs_f64()).ceil());
        let stated = items_in(shorter.length);
        let covered = floor_to_usize((to_f64(stated) * COVERED_SHARE).ceil())
            .max(items_in(MIN_COMPARED).min(stated));
        let alike = gap <= AUDIO_LENGTH_BAR;
        let inside = longer.print.closest(shorter.print, reach, covered);
        let closest = if alike {
            inside
                .into_iter()
                .chain(shorter.print.closest(longer.print, reach, covered))
                .min_by(f64::total_cmp)
        } else {
            inside
        };
        closest
            .filter(|rate| *rate <= SAME_BIT_ERROR_RATE)
            .map(|_rate| {
                if alike {
                    Heard::Alike
                } else if other.length < self.length {
                    Heard::Holds
                } else {
                    Heard::HeldIn
                }
            })
    }

    fn is_covered(self) -> bool {
        self.print.covers().abs_diff(self.length) <= AUDIO_LENGTH_BAR
    }
}

#[derive(Debug, thiserror::Error)]
enum Unprinted {
    #[error("no container cider decodes was found")]
    Probe(#[source] SymphoniaError),
    #[error("the file holds no audio track")]
    NoAudio,
    #[error("no decoder takes the audio track")]
    Codec(#[source] SymphoniaError),
    #[error("the audio's {rate} Hz and {channels} channels are not printed")]
    Unprintable { rate: u32, channels: usize },
    #[error("the audio decodes to less than one item")]
    TooShort,
    #[error("the audio's decode stopped or skipped a packet before the file's end")]
    Cut,
}

impl MediaSource for WatchedFile {
    fn is_seekable(&self) -> bool {
        self.file().is_seekable()
    }

    fn byte_len(&self) -> Option<u64> {
        self.file().byte_len()
    }
}

struct Decode {
    track_id: u32,
    span: Duration,
    printer: Option<Printer>,
    samples: Vec<f32>,
    // Where the next packet must start by: a reader that skipped damaged
    // bytes resumes past it.
    next: Option<Timestamp>,
    // A packet that did not decode leaves a gap unless no audio follows it.
    skipped: bool,
}

impl Decode {
    const fn new(track_id: u32, span: Duration) -> Self {
        Self {
            track_id,
            span,
            printer: None,
            samples: Vec::new(),
            next: None,
            skipped: false,
        }
    }

    // `Break(Ok)` at the file's end or the span's, `Break(Err)` where the
    // audio stops before them.
    fn take(
        &mut self,
        read: Result<Option<Packet>, SymphoniaError>,
        decoder: &mut dyn AudioDecoder,
    ) -> ControlFlow<Result<(), Unprinted>> {
        match read {
            Ok(Some(packet)) if packet.track_id == self.track_id => self.decode(&packet, decoder),
            Ok(Some(_)) => ControlFlow::Continue(()),
            Ok(None) => ControlFlow::Break(Ok(())),
            // A file cut off mid-packet, as a stopped download leaves it,
            // ends where its bytes end.
            Err(SymphoniaError::IoError(err)) if err.kind() == io::ErrorKind::UnexpectedEof => {
                ControlFlow::Break(Ok(()))
            }
            Err(err) => {
                tracing::debug!(error = %err, "the audio stops at a read error");
                ControlFlow::Break(Err(Unprinted::Cut))
            }
        }
    }

    fn decode(
        &mut self,
        packet: &Packet,
        decoder: &mut dyn AudioDecoder,
    ) -> ControlFlow<Result<(), Unprinted>> {
        let resumes = self.next.is_none_or(|next| packet.pts <= next);
        self.next = packet_end(packet);
        if resumes && self.next.is_some() {
            match decoder.decode(packet) {
                Ok(_) if self.skipped => ControlFlow::Break(Err(Unprinted::Cut)),
                Ok(audio) => self.print(&audio),
                Err(SymphoniaError::DecodeError(err)) => {
                    tracing::debug!(error = err, "an audio packet did not decode");
                    self.skipped = true;
                    ControlFlow::Continue(())
                }
                Err(err) => {
                    tracing::debug!(error = %err, "the audio stops at a decode error");
                    ControlFlow::Break(Err(Unprinted::Cut))
                }
            }
        } else {
            ControlFlow::Break(Err(Unprinted::Cut))
        }
    }

    fn print(&mut self, audio: &GenericAudioBufferRef<'_>) -> ControlFlow<Result<(), Unprinted>> {
        let (rate, channels) = (audio.spec().rate(), audio.spec().channels().count());
        let printer = self
            .printer
            .take()
            .map_or_else(|| Printer::new(rate, channels, self.span), Ok);
        match printer {
            Err(err) => ControlFlow::Break(Err(err)),
            Ok(printer) if !printer.takes(rate, channels) => {
                tracing::debug!(
                    rate,
                    channels,
                    "the audio stops where its rate or channels change"
                );
                ControlFlow::Break(Err(Unprinted::Cut))
            }
            Ok(mut printer) => {
                audio.copy_to_vec_interleaved(&mut self.samples);
                printer.push(&self.samples);
                let full = printer.is_full();
                self.printer = Some(printer);
                if full {
                    ControlFlow::Break(Ok(()))
                } else {
                    ControlFlow::Continue(())
                }
            }
        }
    }

    fn finish(self) -> Result<Fingerprint, Unprinted> {
        self.printer
            .ok_or(Unprinted::NoAudio)
            .and_then(Printer::finish)
    }
}

struct Printer {
    rate: u32,
    channels: usize,
    wanted: usize,
    resampler: Resampler,
    pending: VecDeque<f64>,
    chroma: Chroma,
    coder: Coder,
}

impl Printer {
    fn new(rate: u32, channels: usize, span: Duration) -> Result<Self, Unprinted> {
        ((MIN_SOURCE_RATE..=MAX_SOURCE_RATE).contains(&rate) && 0 < channels)
            .then(|| Self {
                rate,
                channels,
                wanted: floor_to_usize(span.as_secs_f64() * f64::from(SAMPLE_RATE)),
                resampler: Resampler::new(rate),
                pending: VecDeque::with_capacity(PENDING_CAPACITY),
                chroma: Chroma::new(),
                coder: Coder::new(),
            })
            .ok_or(Unprinted::Unprintable { rate, channels })
    }

    const fn takes(&self, rate: u32, channels: usize) -> bool {
        self.rate == rate && self.channels == channels
    }

    const fn is_full(&self) -> bool {
        self.wanted == 0
    }

    fn push(&mut self, interleaved: &[f32]) {
        let channels = to_f64(self.channels);
        let mono = interleaved
            .chunks_exact(self.channels)
            .map(|frame| frame.iter().copied().map(f64::from).sum::<f64>() / channels);
        let resampled = self.resampler.feed(mono);
        let taken = resampled.len().min(self.wanted);
        self.wanted -= taken;
        self.pending.extend(resampled.into_iter().take(taken));
        while FRAME_SIZE <= self.pending.len() {
            let chroma = self
                .chroma
                .of_frame(self.pending.range(..FRAME_SIZE).copied());
            self.pending.drain(..FRAME_STEP);
            self.coder.push(chroma);
        }
    }

    fn finish(self) -> Result<Fingerprint, Unprinted> {
        let items = self.coder.items;
        (!items.is_empty())
            .then_some(Fingerprint { items })
            .ok_or(Unprinted::TooShort)
    }
}

// A windowed-sinc low-pass resampler: output sample n lies at input sample
// n * step, so two copies of one recording at different rates stay aligned.
struct Resampler {
    step: f64,
    half: usize,
    kernel: Vec<f64>,
    input: VecDeque<f64>,
    dropped: usize,
    produced: usize,
}

impl Resampler {
    fn new(rate: u32) -> Self {
        let step = f64::from(rate) / f64::from(SAMPLE_RATE);
        let cutoff = ROLLOFF * NYQUIST * step.recip().min(1.0);
        let width = to_f64(SIDES) * cutoff;
        let half = floor_to_usize((ZERO_CROSSINGS / width).ceil());
        let kernel = (0..=PHASES)
            .flat_map(|phase| {
                (0..SIDES * half).map(move |tap| {
                    let offset = to_f64(tap + 1) - to_f64(half) - to_f64(phase) / to_f64(PHASES);
                    windowed_sinc(offset, width, half)
                })
            })
            .collect();
        Self {
            step,
            half,
            kernel,
            input: std::iter::repeat_n(0.0, half).collect(),
            dropped: 0,
            produced: 0,
        }
    }

    fn feed<I>(&mut self, samples: I) -> Vec<f64>
    where
        I: Iterator<Item = f64>,
    {
        self.input.extend(samples);
        let taps = SIDES * self.half;
        let available = self.dropped + self.input.len();
        let mut out = Vec::new();
        loop {
            let centre = self.centre();
            let at = floor_to_usize(centre);
            if available <= at + self.half {
                break;
            }
            let phase = floor_to_usize(((centre - centre.floor()) * to_f64(PHASES)).round());
            let first = at + 1 - self.half - self.dropped;
            let weights = &self.kernel[phase * taps..(phase + 1) * taps];
            let window = self.input.range(first..first + taps);
            out.push(
                weights
                    .iter()
                    .zip(window)
                    .map(|(weight, sample)| weight * sample)
                    .sum(),
            );
            self.produced += 1;
        }
        let next_first = floor_to_usize(self.centre()) + 1 - self.half;
        let drop = next_first
            .saturating_sub(self.dropped)
            .min(self.input.len());
        self.input.drain(..drop);
        self.dropped += drop;
        out
    }

    fn centre(&self) -> f64 {
        to_f64(self.produced).mul_add(self.step, to_f64(self.half))
    }
}

struct Chroma {
    fft: Arc<dyn Fft<f64>>,
    buffer: Vec<Complex64>,
    scratch: Vec<Complex64>,
    window: Vec<f64>,
    first_bin: usize,
    bands: Vec<usize>,
}

impl Chroma {
    fn new() -> Self {
        let fft = FftPlanner::new().plan_fft_forward(FRAME_SIZE);
        let zero = Complex64::new(0.0, 0.0);
        let window = (0..FRAME_SIZE)
            .map(|at| {
                let angle = TAU * to_f64(at) / to_f64(FRAME_SIZE - 1);
                HAMMING[1].mul_add(-angle.cos(), HAMMING[0])
            })
            .collect();
        let first_bin = bin_of(MIN_FREQ).max(1);
        let bands = (first_bin..bin_of(MAX_FREQ).min(FRAME_SIZE / 2))
            .map(|bin| {
                let freq = to_f64(bin) * f64::from(SAMPLE_RATE) / to_f64(FRAME_SIZE);
                let octave = (freq / LOWEST_A).log2();
                floor_to_usize(to_f64(BANDS) * (octave - octave.floor()))
            })
            .collect();
        Self {
            scratch: vec![zero; fft.get_inplace_scratch_len()],
            fft,
            buffer: vec![zero; FRAME_SIZE],
            window,
            first_bin,
            bands,
        }
    }

    fn of_frame<I>(&mut self, frame: I) -> [f64; BANDS]
    where
        I: Iterator<Item = f64>,
    {
        for ((slot, sample), weight) in self.buffer.iter_mut().zip(frame).zip(&self.window) {
            *slot = Complex64::new(sample * weight, 0.0);
        }
        self.fft
            .process_with_scratch(&mut self.buffer, &mut self.scratch);
        self.buffer[self.first_bin..].iter().zip(&self.bands).fold(
            [0.0; BANDS],
            |mut chroma, (bin, &band)| {
                chroma[band] += bin.norm_sqr();
                chroma
            },
        )
    }
}

struct Coder {
    recent: VecDeque<[f64; BANDS]>,
    image: Vec<[f64; BANDS + 1]>,
    items: Vec<u32>,
}

impl Coder {
    fn new() -> Self {
        Self {
            recent: VecDeque::with_capacity(CHROMA_FILTER.len() + 1),
            image: Vec::new(),
            items: Vec::new(),
        }
    }

    fn push(&mut self, chroma: [f64; BANDS]) {
        self.recent.push_back(chroma);
        if CHROMA_FILTER.len() < self.recent.len() {
            self.recent.pop_front();
        }
        if self.recent.len() == CHROMA_FILTER.len() {
            let blurred = self.recent.iter().zip(CHROMA_FILTER).fold(
                [0.0; BANDS],
                |mut sum, (row, weight)| {
                    for (total, value) in sum.iter_mut().zip(row) {
                        *total = weight.mul_add(*value, *total);
                    }
                    sum
                },
            );
            self.add_row(normalised(blurred));
        }
    }

    fn add_row(&mut self, row: [f64; BANDS]) {
        let above = self.sums_above(self.image.len());
        let mut next = ZERO_SUMS;
        let mut running = 0.0;
        for (band, value) in row.iter().enumerate() {
            running += value;
            next[band + 1] = above[band + 1] + running;
        }
        self.image.push(next);
        let rows = self.image.len();
        if WIDEST <= rows {
            let at = rows - WIDEST;
            let item = CLASSIFIERS.iter().fold(0, |bits, classifier| {
                (bits << BITS_PER_CLASSIFIER) | classifier.code(self, at)
            });
            self.items.push(item);
        }
    }

    fn sums_above(&self, row: usize) -> [f64; BANDS + 1] {
        row.checked_sub(1)
            .map_or(ZERO_SUMS, |previous| self.image[previous])
    }

    fn area(&self, rows: Range<usize>, bands: Range<usize>) -> f64 {
        let (top, bottom) = (self.sums_above(rows.start), self.sums_above(rows.end));
        bottom[bands.end] - top[bands.end] - bottom[bands.start] + top[bands.start]
    }
}

#[derive(Debug, Clone, Copy)]
enum Shape {
    Whole,
    BandHalves,
    TimeHalves,
    Diagonals,
    BandMiddle,
    TimeMiddle,
}

#[derive(Debug, Clone, Copy)]
struct Classifier {
    shape: Shape,
    band: usize,
    height: usize,
    width: usize,
    thresholds: [f64; 3],
}

impl Classifier {
    const fn new(
        shape: Shape,
        band: usize,
        height: usize,
        width: usize,
        thresholds: [f64; 3],
    ) -> Self {
        Self {
            shape,
            band,
            height,
            width,
            thresholds,
        }
    }

    fn code(&self, coder: &Coder, at: usize) -> u32 {
        let (width, height) = (self.width, self.height);
        let area = |time: Range<usize>, bands: Range<usize>| {
            coder.area(
                at + time.start..at + time.end,
                self.band + bands.start..self.band + bands.end,
            )
        };
        let (inside, outside) = match self.shape {
            Shape::Whole => (area(0..width, 0..height), 0.0),
            Shape::BandHalves => (
                area(0..width, height / 2..height),
                area(0..width, 0..height / 2),
            ),
            Shape::TimeHalves => (
                area(width / 2..width, 0..height),
                area(0..width / 2, 0..height),
            ),
            Shape::Diagonals => (
                area(0..width / 2, height / 2..height) + area(width / 2..width, 0..height / 2),
                area(0..width / 2, 0..height / 2) + area(width / 2..width, height / 2..height),
            ),
            Shape::BandMiddle => (
                area(0..width, height / 3..2 * (height / 3)),
                area(0..width, 0..height / 3) + area(0..width, 2 * (height / 3)..height),
            ),
            Shape::TimeMiddle => (
                area(width / 3..2 * (width / 3), 0..height),
                area(0..width / 3, 0..height) + area(2 * (width / 3)..width, 0..height),
            ),
        };
        let response = inside.ln_1p() - outside.ln_1p();
        let level = self
            .thresholds
            .iter()
            .filter(|&&threshold| threshold <= response)
            .count();
        GRAY[level]
    }
}

/// The fingerprint of the first `span` of the audio in the file at `path`,
/// taken by `program` in a child process.
///
/// `None` when the file holds no audio cider decodes (an Opus file included),
/// its sample rate lies outside 8 to 192 kHz, it decodes to less than one item
/// or its decode stops or skips before the file's end, and when the child
/// fails, runs past 30 s or writes more or other than a fingerprint.
pub async fn of(program: &Program, path: &Path, span: Duration) -> Option<Fingerprint> {
    let options = [format!("--{SPAN_FLAG}"), span.as_millis().to_string()];
    program
        .ask(SUBCOMMAND, &options, path, widen(wire_limit(span)))
        .await
        .and_then(|output| Fingerprint::from_wire(&output))
        .inspect_err(|failure| {
            tracing::warn!(
                file = %redact::log_excerpt(&path.to_string_lossy()),
                error = %failure,
                "the audio fingerprint's child process gave no fingerprint; read as none",
            );
        })
        .ok()
        .flatten()
}

/// Writes the wire form of the fingerprint of the first `span` of the audio in
/// the file at `path` to `out`, or nothing when it has none.
///
/// # Errors
/// When the file does not open or read, its decode does not complete, or `out`
/// does not take the bytes.
pub async fn answer<W>(path: &Path, span: Duration, mut out: W) -> Result<(), AnswerError>
where
    W: Write,
{
    let printed = decoded(path, span).await?;
    out.write_all(&printed.map(|print| print.to_wire()).unwrap_or_default())
        .and_then(|()| out.flush())
        .map_err(AnswerError::Write)
}

async fn decoded(path: &Path, span: Duration) -> Result<Option<Fingerprint>, AnswerError> {
    let target = path.to_path_buf();
    fs::blocking(path, move || print_blocking(&target, span)).await
}

fn items_in(length: Duration) -> usize {
    floor_to_usize(length.as_secs_f64() / ITEM.as_secs_f64()).saturating_sub(LEAD_STEPS)
}

fn wire_limit(span: Duration) -> usize {
    let items = floor_to_usize(span.as_secs_f64() * f64::from(SAMPLE_RATE)) / FRAME_STEP + 1;
    WIRE_MAGIC.len() + items * ITEM_BYTES
}

fn print_blocking(path: &Path, span: Duration) -> Result<Option<Fingerprint>, AnswerError> {
    let (source, watch) = WatchedFile::open_blocking(path).map_err(AnswerError::Open)?;
    let printed = decode_file_blocking(source, path, span);
    watch.failure().map_or_else(
        || {
            Ok(printed
                .inspect_err(|err| {
                    tracing::debug!(path = %path.display(), error = ?err, "no audio fingerprint");
                })
                .ok())
        },
        |err| Err(AnswerError::Read(err)),
    )
}

fn decode_file_blocking(
    source: WatchedFile,
    path: &Path,
    span: Duration,
) -> Result<Fingerprint, Unprinted> {
    let mut hint = Hint::new();
    if let Some(extension) = path.extension().and_then(OsStr::to_str) {
        hint.with_extension(extension);
    }
    let stream = MediaSourceStream::new(Box::new(source), MediaSourceStreamOptions::default());
    let mut format = symphonia::default::get_probe()
        .probe(
            &hint,
            stream,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(Unprinted::Probe)?;
    let track = format
        .default_track(TrackType::Audio)
        .ok_or(Unprinted::NoAudio)?;
    let track_id = track.id;
    let params = track
        .codec_params
        .as_ref()
        .and_then(CodecParameters::audio)
        .ok_or(Unprinted::NoAudio)?;
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(params, &AudioDecoderOptions::default())
        .map_err(Unprinted::Codec)?;
    decode_blocking(format.as_mut(), decoder.as_mut(), track_id, span)
}

fn decode_blocking(
    format: &mut dyn FormatReader,
    decoder: &mut dyn AudioDecoder,
    track_id: u32,
    span: Duration,
) -> Result<Fingerprint, Unprinted> {
    let mut decode = Decode::new(track_id, span);
    (0..MAX_PACKETS)
        .find_map(|_packet| decode.take(format.next_packet(), decoder).break_value())
        .unwrap_or(Err(Unprinted::Cut))
        .and_then(|()| decode.finish())
}

fn packet_end(packet: &Packet) -> Option<Timestamp> {
    packet
        .pts
        .checked_add(packet.dur)
        .and_then(|end| end.checked_add(packet.trim_start))
        .and_then(|end| end.checked_add(packet.trim_end))
}

fn bin_of(freq: f64) -> usize {
    floor_to_usize((to_f64(FRAME_SIZE) * freq / f64::from(SAMPLE_RATE)).round())
}

fn windowed_sinc(offset: f64, width: f64, half: usize) -> f64 {
    let along = offset / to_f64(half);
    let window = BLACKMAN[2].mul_add(
        (TAU * along).cos(),
        BLACKMAN[1].mul_add((PI * along).cos(), BLACKMAN[0]),
    );
    let angle = PI * width * offset;
    let sinc = if angle.abs() < f64::EPSILON {
        1.0
    } else {
        angle.sin() / angle
    };
    width * sinc * window
}

fn normalised(row: [f64; BANDS]) -> [f64; BANDS] {
    let norm = row.iter().map(|value| value * value).sum::<f64>().sqrt();
    if norm < SILENT_NORM {
        [0.0; BANDS]
    } else {
        row.map(|value| value / norm)
    }
}

// allow-reason: the counts converted here are lengths of in-memory buffers, far below 2^53, so the conversion is exact.
#[allow(clippy::as_conversions, clippy::cast_precision_loss)]
const fn to_f64(count: usize) -> f64 {
    count as f64
}

// allow-reason: const context has no `From`, and usize is at most 64 bits wide on every target cider builds for, so the cast widens.
#[allow(clippy::as_conversions)]
const fn widen(count: usize) -> u64 {
    count as u64
}

// allow-reason: every value converted is finite and non-negative, so the cast floors it; one past usize::MAX saturates, which only a span longer than any file asks for.
#[allow(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn floor_to_usize(value: f64) -> usize {
    value as usize
}

#[cfg(test)]
mod test;
