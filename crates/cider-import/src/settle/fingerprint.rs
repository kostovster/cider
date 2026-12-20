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
use std::error::Error;
use std::f64::consts::{PI, TAU};
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::ops::{ControlFlow, Range};
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, OnceLock};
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
use tokio::io::AsyncReadExt as _;
use tokio::process::{Child, Command};

use super::{AUDIO_LENGTH_BAR, Heard, SlotCopy};
use crate::fs::{self, FileOpError};

/// The `ciderd` subcommand a fingerprint's child process runs, as
/// `fingerprint --span-ms <milliseconds> -- <file>`.
pub const SUBCOMMAND: &str = "fingerprint";

/// The long flag, without its dashes, naming [`SUBCOMMAND`]'s span.
pub const SPAN_FLAG: &str = "span-ms";

const CHILD_TIMEOUT: Duration = Duration::from_secs(30);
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

/// The `ciderd` binary whose [`SUBCOMMAND`] fingerprints a file in a child
/// process.
#[derive(Debug)]
pub struct Program {
    binary: PathBuf,
}

impl Program {
    pub const fn new(binary: PathBuf) -> Self {
        Self { binary }
    }

    fn command(&self, path: &Path, span: Duration) -> Command {
        let mut command = Command::new(&self.binary);
        command
            .arg(SUBCOMMAND)
            .arg(format!("--{SPAN_FLAG}"))
            .arg(span.as_millis().to_string())
            .arg("--")
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        command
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
enum ChildFailure {
    #[error("the child process did not start")]
    Spawn(#[source] io::Error),
    #[error("the child process's output did not read")]
    Read(#[source] io::Error),
    #[error("the child process's end did not read")]
    Wait(#[source] io::Error),
    #[error("the child process ran past {CHILD_TIMEOUT:?} and was stopped")]
    TimedOut,
    #[error("the child process wrote more than a fingerprint of the span")]
    Oversize,
    #[error("the child process ended with {0}")]
    Exited(ExitStatus),
    #[error("the child process wrote no fingerprint form")]
    Malformed,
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

// symphonia reads an I/O error as the end of the audio; the source keeps the
// first one, so a file that does not read is told apart from one with no audio.
struct AudioSource {
    file: File,
    failure: Arc<OnceLock<io::Error>>,
}

impl AudioSource {
    fn kept<T>(&self, result: io::Result<T>) -> io::Result<T> {
        result.map_err(|err| {
            let kind = err.kind();
            self.failure.get_or_init(|| err);
            io::Error::from(kind)
        })
    }
}

impl MediaSource for AudioSource {
    fn is_seekable(&self) -> bool {
        self.file.is_seekable()
    }

    fn byte_len(&self) -> Option<u64> {
        self.file.byte_len()
    }
}

impl Read for AudioSource {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read = self.file.read(buf);
        self.kept(read)
    }
}

impl Seek for AudioSource {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let at = self.file.seek(pos);
        self.kept(at)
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
    ask(program.command(path, span), wire_limit(span))
        .await
        .and_then(|output| Fingerprint::from_wire(&output))
        .inspect_err(|failure| {
            let failure: &(dyn Error + 'static) = failure;
            tracing::warn!(
                file = %redact::log_excerpt(&path.to_string_lossy()),
                error = failure,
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

async fn ask(mut command: Command, limit: usize) -> Result<Vec<u8>, ChildFailure> {
    let mut child = command.spawn().map_err(ChildFailure::Spawn)?;
    let answered = tokio::time::timeout(CHILD_TIMEOUT, output_of(&mut child, limit))
        .await
        .unwrap_or(Err(ChildFailure::TimedOut));
    if answered.is_err() {
        child.kill().await.unwrap_or_else(
            |err| tracing::debug!(error = %err, "the fingerprint child was already gone"),
        );
    }
    answered
}

async fn output_of(child: &mut Child, limit: usize) -> Result<Vec<u8>, ChildFailure> {
    let mut output = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        stdout
            .take(widen(limit) + 1)
            .read_to_end(&mut output)
            .await
            .map_err(ChildFailure::Read)?;
    }
    if output.len() <= limit {
        let status = child.wait().await.map_err(ChildFailure::Wait)?;
        status
            .success()
            .then_some(output)
            .ok_or(ChildFailure::Exited(status))
    } else {
        Err(ChildFailure::Oversize)
    }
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
    let file = std::fs::File::open(path).map_err(AnswerError::Open)?;
    let failure = Arc::new(OnceLock::new());
    let source = AudioSource {
        file,
        failure: Arc::clone(&failure),
    };
    let printed = decode_file_blocking(source, path, span);
    Arc::into_inner(failure)
        .and_then(OnceLock::into_inner)
        .map_or_else(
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
    source: AudioSource,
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
mod test {
    #![allow(
        clippy::expect_used,
        clippy::as_conversions,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use std::ops::ControlFlow;

    use cider_core::{MbId, MediaType, ProfileLanguage, QualityProfile, QualityTier};
    use cider_test_support::media_files::{self, melody};
    use proptest::prelude::{ProptestConfig, any, prop_assert_eq, proptest};
    use symphonia::core::codecs::CodecParameters;
    use symphonia::core::codecs::audio::AudioDecoderOptions;
    use symphonia::core::formats::probe::Hint;
    use symphonia::core::formats::{FormatOptions, TrackType};
    use symphonia::core::io::{MediaSourceStream, MediaSourceStreamOptions};
    use symphonia::core::meta::MetadataOptions;
    use symphonia::core::packet::Packet;
    use symphonia::core::units::{Duration as Ticks, Timestamp};

    use crate::audio_fixtures;
    use crate::settle::{Claim, Heard, Judgement, SlotCopy, judge};

    use super::{
        AnswerError, Decode, Fingerprint, ITEM, LEAD_STEPS, LONGEST, Listener, Program,
        SAMPLE_RATE, Stated, Unprinted, answer, decoded, of, to_f64,
    };

    const WARM_AND_EASY: &str = "8df2716b-3c5e-4b6a-9d7f-1e2a3b4c5d6e";
    const WARM_AND_EASY_CD: &str = "f1e2d3c4-b5a6-4978-8877-665544332211";
    const CD_RATE: u32 = 44_100;
    const STUDIO_RATE: u32 = 48_000;
    const FLAC_BLOCK: usize = 4096;
    const SAME: f64 = 0.12;
    const APART: f64 = 0.3;
    const SECOND: Duration = Duration::from_secs(1);
    const WHOLE: Duration = Duration::from_mins(10);
    const STUB: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/fingerprint-child.sh"
    );
    const ASKED: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/fingerprint-asked.sh"
    );

    // Sascha Braemer 'Nitro': the held 25 s MP3 is the first 25 s of the 40 s FLAC.
    #[tokio::test]
    async fn a_prefix_prints_as_the_start_of_the_whole_recording() {
        let dir = tempfile::tempdir().expect("tempdir");
        let whole = stereo(&melody(7, CD_RATE, 40.0));
        let prefix = &whole[..whole.len() * 25 / 40];
        let flac = write(dir.path(), "Nitro.flac", &flac_bytes(CD_RATE, 2, &whole));
        let mp3 = write(dir.path(), "Nitro.wav", &wav(CD_RATE, 2, prefix));
        let full = print(&flac, WHOLE).await;
        let cut = print(&mp3, WHOLE).await;
        assert!(
            near(cut.covers(), 25),
            "the 25 s prefix covers about 25 s: {:?}",
            cut.covers()
        );
        assert!(
            near(full.covers(), 40),
            "the 40 s recording covers about 40 s: {:?}",
            full.covers()
        );
        let rate = full.bit_error_rate_at(&cut, 0).expect("an overlap");
        assert!(
            rate < 0.01,
            "the prefix prints as the recording's start: {rate}"
        );
    }

    // Netsky 'Moving With You': the held 270 s file is the first 270 s of the
    // 314 s copy, cut off as a stopped download leaves it.
    #[tokio::test]
    async fn a_truncated_download_prints_the_audio_before_its_cut() {
        let dir = tempfile::tempdir().expect("tempdir");
        let whole = flac_bytes(SAMPLE_RATE, 1, &melody(11, SAMPLE_RATE, 314.0));
        let cut_at = whole.len() * 270 / 314;
        let full = write(dir.path(), "Moving With You.flac", &whole);
        let cut = write(dir.path(), "Moving With You (1).flac", &whole[..cut_at]);
        let full = print(&full, WHOLE).await;
        let cut = print(&cut, WHOLE).await;
        assert!(
            near(cut.covers(), 270),
            "the cut copy covers about 270 s: {:?}",
            cut.covers()
        );
        let rate = full.bit_error_rate_at(&cut, 0).expect("an overlap");
        assert!(
            rate < 0.01,
            "the cut copy prints as the recording's start: {rate}"
        );
    }

    // Scuba 'Personality': the CD-length MP3 lies inside the digital edition's
    // FLAC, which runs a 38 s lead-in first.
    #[tokio::test]
    async fn a_longer_lead_in_puts_the_shorter_copy_at_its_offset() {
        let dir = tempfile::tempdir().expect("tempdir");
        let longer = [melody(3, STUDIO_RATE, 38.0), melody(5, STUDIO_RATE, 90.0)].concat();
        let shorter = stereo(&melody(5, CD_RATE, 90.0));
        let flac = write(
            dir.path(),
            "Personality.flac",
            &flac_bytes(STUDIO_RATE, 1, &longer),
        );
        let mp3 = write(dir.path(), "Personality.wav", &wav(CD_RATE, 2, &shorter));
        let longer = print(&flac, WHOLE).await;
        let shorter = print(&mp3, WHOLE).await;
        let offset = (38.0 / ITEM.as_secs_f64()).round() as usize;
        let at_offset = longer
            .bit_error_rate_at(&shorter, offset)
            .expect("an overlap");
        let at_start = longer.bit_error_rate_at(&shorter, 0).expect("an overlap");
        assert!(
            at_offset < SAME,
            "the shorter copy prints alike at the lead-in's end: {at_offset}"
        );
        assert!(
            APART < at_start,
            "the shorter copy prints apart at the start: {at_start}"
        );
    }

    // Skeewiff 'Smash & Grab': one recording held at 44.1 kHz stereo and found
    // again at 48 kHz mono.
    #[tokio::test]
    async fn one_recording_at_another_rate_and_channel_count_prints_alike() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cd = stereo(&melody(9, CD_RATE, 30.0));
        let cd = write(dir.path(), "cd.wav", &wav(CD_RATE, 2, &cd));
        let studio = melody(9, STUDIO_RATE, 30.0);
        let studio = write(dir.path(), "studio.wav", &wav(STUDIO_RATE, 1, &studio));
        let cd = print(&cd, WHOLE).await;
        let studio = print(&studio, WHOLE).await;
        let rate = cd.bit_error_rate_at(&studio, 0).expect("an overlap");
        assert!(rate < SAME, "the two copies print alike: {rate}");
    }

    // Landslide: another take of the track, 21 s longer, is another recording.
    #[tokio::test]
    async fn another_recording_prints_apart_at_every_shift() {
        let dir = tempfile::tempdir().expect("tempdir");
        let take = write(
            dir.path(),
            "take.wav",
            &wav(CD_RATE, 1, &melody(21, CD_RATE, 60.0)),
        );
        let other = melody(22, CD_RATE, 81.0);
        let other = write(dir.path(), "other.wav", &wav(CD_RATE, 1, &other));
        let take = print(&take, WHOLE).await;
        let other = print(&other, WHOLE).await;
        let longest = (21.0 / ITEM.as_secs_f64()).ceil() as usize;
        let closest = (0..=longest)
            .filter_map(|shift| other.bit_error_rate_at(&take, shift))
            .fold(1.0_f64, f64::min);
        assert!(
            APART < closest,
            "another recording prints apart at every shift: {closest}"
        );
    }

    // Layo & Bushwacka! 'Night Works': a 70-minute image is printed over the
    // span asked for, never further.
    #[tokio::test]
    async fn the_span_bounds_the_audio_printed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let image = wav(SAMPLE_RATE, 1, &melody(4, SAMPLE_RATE, 90.0));
        let image = write(dir.path(), "Night Works.wav", &image);
        let first = print(&image, Duration::from_secs(20)).await;
        assert!(
            first.covers() <= Duration::from_secs(20),
            "a 20 s span covers at most 20 s: {:?}",
            first.covers()
        );
        assert!(
            near(first.covers(), 20),
            "a 20 s span covers about 20 s: {:?}",
            first.covers()
        );
    }

    // Netsky 'Moving With You': the held 270 s file is the first 270 s of the
    // 314 s copy, which agrees with its 313 s track, at one tier.
    #[tokio::test]
    async fn a_whole_copy_at_its_tracks_length_replaces_the_cut_it_holds() {
        let dir = tempfile::tempdir().expect("tempdir");
        let whole = flac_bytes(SAMPLE_RATE, 1, &melody(11, SAMPLE_RATE, 314.0));
        let cut_at = whole.len() * 270 / 314;
        let full = write(dir.path(), "Moving With You.flac", &whole);
        let cut = write(dir.path(), "03 Moving With You.flac", &whole[..cut_at]);
        let heard = heard((&full, 314), (&cut, 270)).await;
        assert_eq!(Some(Heard::Holds), heard, "the copy holds the cut");
        let held = copy(&cut, QualityTier::Flac, 270, Claim::NumberAndTitle);
        let candidate = SlotCopy {
            heard: BTreeMap::from([(cut.clone(), Heard::Holds)]),
            ..copy(&full, QualityTier::Flac, 314, Claim::NumberAndTitle)
        };
        let at_its_length = SlotCopy {
            at_slot_length: true,
            ..candidate.clone()
        };
        assert_eq!(
            (vec![Judgement::Replaces], vec![Judgement::Distinct]),
            (verdicts(&held, at_its_length), verdicts(&held, candidate)),
            "the copy replaces the cut once it agrees with its track's length, else both stay",
        );
    }

    // Sascha Braemer 'Nitro': the held 25 s MP3 is the first 25 s of the 40 s
    // FLAC, which carries the track's recording id; MusicBrainz lists 24 s.
    #[tokio::test]
    async fn a_better_copy_of_the_tracks_recording_holding_the_held_prefix_replaces_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let whole = stereo(&melody(7, CD_RATE, 40.0));
        let prefix = &whole[..whole.len() * 25 / 40];
        let flac = write(
            dir.path(),
            "14 - Nitro.flac",
            &flac_bytes(CD_RATE, 2, &whole),
        );
        let mp3 = write(dir.path(), "14 - Nitro.wav", &wav(CD_RATE, 2, prefix));
        let heard = heard((&mp3, 25), (&flac, 40)).await;
        assert_eq!(Some(Heard::HeldIn), heard, "the FLAC holds the prefix");
        let held = copy(&mp3, QualityTier::Mp3_320, 25, Claim::RecordingId);
        let candidate = SlotCopy {
            heard: BTreeMap::from([(mp3.clone(), Heard::Holds)]),
            ..copy(&flac, QualityTier::Flac, 40, Claim::RecordingId)
        };
        assert_eq!(
            vec![Judgement::Replaces],
            verdicts(&held, candidate),
            "the better FLAC of the track's recording replaces the prefix it holds"
        );
    }

    // Scuba 'Personality': the CD-length MP3 lies inside the digital
    // edition's FLAC, whose 38 s longer lead-in agrees with the stored track.
    #[tokio::test]
    async fn a_copy_with_a_longer_lead_in_at_its_tracks_length_replaces_the_shorter_one() {
        let dir = tempfile::tempdir().expect("tempdir");
        let longer = [melody(3, STUDIO_RATE, 38.0), melody(5, STUDIO_RATE, 90.0)].concat();
        let shorter = stereo(&melody(5, CD_RATE, 90.0));
        let flac = write(
            dir.path(),
            "Personality.flac",
            &flac_bytes(STUDIO_RATE, 1, &longer),
        );
        let mp3 = write(dir.path(), "Personality.wav", &wav(CD_RATE, 2, &shorter));
        let heard = heard((&flac, 128), (&mp3, 90)).await;
        assert_eq!(Some(Heard::Holds), heard, "the FLAC holds the MP3");
        let held = copy(&mp3, QualityTier::Mp3_320, 90, Claim::NumberAndTitle);
        let candidate = SlotCopy {
            at_slot_length: true,
            heard: BTreeMap::from([(mp3.clone(), Heard::Holds)]),
            ..copy(&flac, QualityTier::Flac, 128, Claim::NumberAndTitle)
        };
        assert_eq!(
            vec![Judgement::Replaces],
            verdicts(&held, candidate),
            "the FLAC at the track's length replaces the MP3 it holds"
        );
    }

    // The 2 Bears 'Work': the held 263 s file holds the folder's 252 s copy of
    // its recording.
    #[tokio::test]
    async fn a_copy_inside_the_held_file_of_its_recording_is_redundant() {
        let dir = tempfile::tempdir().expect("tempdir");
        let whole = melody(12, SAMPLE_RATE, 263.0);
        let shorter = &whole[..whole.len() * 252 / 263];
        let held_path = write(dir.path(), "04 - Work.wav", &wav(SAMPLE_RATE, 1, &whole));
        let copy_path = write(
            dir.path(),
            "01-04 - Work.wav",
            &wav(SAMPLE_RATE, 1, shorter),
        );
        let heard = heard((&copy_path, 252), (&held_path, 263)).await;
        assert_eq!(Some(Heard::HeldIn), heard, "the held file holds the copy");
        let held = copy(&held_path, QualityTier::Mp3_320, 263, Claim::RecordingId);
        let candidate = SlotCopy {
            heard: BTreeMap::from([(held_path.clone(), Heard::HeldIn)]),
            ..copy(&copy_path, QualityTier::Mp3_320, 252, Claim::RecordingId)
        };
        assert_eq!(
            vec![Judgement::Redundant],
            verdicts(&held, candidate),
            "the copy the held file holds is redundant"
        );
    }

    // The 2 Bears 'Warm & Easy': one audio under two recording ids.
    #[tokio::test]
    async fn one_audio_under_two_recording_ids_stays_two_contents() {
        let dir = tempfile::tempdir().expect("tempdir");
        let audio = wav(SAMPLE_RATE, 1, &melody(13, SAMPLE_RATE, 183.0));
        let first = write(dir.path(), "05 - Warm & Easy.wav", &audio);
        let second = write(dir.path(), "01-05 - Warm & Easy.wav", &audio);
        assert_eq!(
            Some(Heard::Alike),
            heard((&second, 183), (&first, 183)).await,
            "the two print alike"
        );
        let held = SlotCopy {
            recording: Some(mbid(WARM_AND_EASY)),
            ..copy(&first, QualityTier::Mp3_320, 183, Claim::RecordingId)
        };
        let candidate = SlotCopy {
            recording: Some(mbid(WARM_AND_EASY_CD)),
            ..copy(&second, QualityTier::Mp3_320, 183, Claim::Loose)
        };
        let heard_alike = SlotCopy {
            heard: BTreeMap::from([(first.clone(), Heard::Alike)]),
            ..candidate.clone()
        };
        assert_eq!(
            (false, vec![Judgement::Distinct]),
            (
                candidate.needs_hearing(&held, &music()),
                verdicts(&held, heard_alike)
            ),
            "unequal recording ids are never heard, and alike prints never join them",
        );
    }

    // Landslide 'Drum and Bossa': another take, 21 s longer.
    #[tokio::test]
    async fn another_take_21_s_longer_is_not_heard_inside_the_held_one() {
        let dir = tempfile::tempdir().expect("tempdir");
        let take = write(
            dir.path(),
            "take.wav",
            &wav(CD_RATE, 1, &melody(21, CD_RATE, 60.0)),
        );
        let other = write(
            dir.path(),
            "other.wav",
            &wav(CD_RATE, 1, &melody(22, CD_RATE, 81.0)),
        );
        assert_eq!(
            None,
            heard((&other, 81), (&take, 60)).await,
            "another take relates to nothing"
        );
    }

    // A truncated file whose header still states the whole length, and one
    // whose header states more than its audio, print too little to decide.
    #[tokio::test]
    async fn a_print_shorter_than_its_files_stated_length_relates_to_nothing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let whole = melody(11, SAMPLE_RATE, 314.0);
        let full = write(dir.path(), "full.wav", &wav(SAMPLE_RATE, 1, &whole));
        let cut = &whole[..whole.len() * 270 / 314];
        let cut = write(dir.path(), "cut.wav", &wav(SAMPLE_RATE, 1, cut));
        let prefix = &whole[..whole.len() * 25 / 314];
        let prefix = write(dir.path(), "prefix.wav", &wav(SAMPLE_RATE, 1, prefix));
        let short = &whole[..whole.len() * 5 / 314];
        let short = write(dir.path(), "short.wav", &wav(SAMPLE_RATE, 1, short));
        assert_eq!(
            [Some(Heard::HeldIn), None, None, None, None],
            [
                heard((&cut, 270), (&full, 314)).await,
                heard((&cut, 300), (&full, 314)).await,
                heard((&prefix, 312), (&full, 314)).await,
                heard((&prefix, 300), (&full, 314)).await,
                heard((&short, 25), (&full, 314)).await,
            ],
            "only a print covering its file's stated length within 3 s is heard",
        );
    }

    // A file shorter than the floor is compared whole, never in part.
    #[tokio::test]
    async fn a_short_file_is_heard_only_over_its_whole_length() {
        let dir = tempfile::tempdir().expect("tempdir");
        let whole = melody(7, SAMPLE_RATE, 40.0);
        let full = write(dir.path(), "full.wav", &wav(SAMPLE_RATE, 1, &whole));
        let start = whole.len() * 15 / 40;
        let inner = write(
            dir.path(),
            "inner.wav",
            &wav(SAMPLE_RATE, 1, &whole[start..start + whole.len() * 20 / 40]),
        );
        let beyond = write(
            dir.path(),
            "beyond.wav",
            &wav(
                SAMPLE_RATE,
                1,
                &[
                    &whole[whole.len() * 30 / 40..],
                    &melody(8, SAMPLE_RATE, 10.0)[..],
                ]
                .concat(),
            ),
        );
        assert_eq!(
            [Some(Heard::HeldIn), None],
            [
                heard((&inner, 20), (&full, 40)).await,
                heard((&beyond, 20), (&full, 40)).await,
            ],
            "a 20 s file inside the 40 s one is heard; one half of which runs past it is not",
        );
    }

    // A FLAC whose frames in the middle are damaged decodes with a gap.
    #[tokio::test]
    async fn a_file_damaged_in_the_middle_answers_no_fingerprint() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut damaged = flac_bytes(SAMPLE_RATE, 1, &melody(14, SAMPLE_RATE, 60.0));
        let middle = damaged.len() / 2;
        for byte in &mut damaged[middle..middle + 20_000] {
            *byte ^= 0x5A;
        }
        let damaged = write(dir.path(), "damaged.flac", &damaged);
        let mut out = Vec::new();
        answer(&damaged, WHOLE, &mut out)
            .await
            .expect("a damaged file still answers");
        assert!(out.is_empty(), "a decode with a gap gives no fingerprint");
    }

    // Layo & Bushwacka! 'Night Works': an image holding the track's audio
    // agrees with no track's length, so it keeps no claim from the track's file.
    #[tokio::test]
    async fn an_image_holding_the_track_does_not_take_its_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let image = [
            melody(30, SAMPLE_RATE, 31.0),
            melody(31, SAMPLE_RATE, 20.0),
            melody(32, SAMPLE_RATE, 40.0),
        ]
        .concat();
        let image = write(dir.path(), "Night Works.wav", &wav(SAMPLE_RATE, 1, &image));
        let track = write(
            dir.path(),
            "02 - Ladies and Gentlemen.wav",
            &wav(SAMPLE_RATE, 1, &melody(31, SAMPLE_RATE, 20.0)),
        );
        let heard = heard((&image, 91), (&track, 20)).await;
        assert_eq!(Some(Heard::Holds), heard, "the image holds the track");
        let held = SlotCopy {
            heard: BTreeMap::from([(track.clone(), Heard::Holds)]),
            ..copy(&image, QualityTier::Flac, 91, Claim::NumberAndTitle)
        };
        let candidate = SlotCopy {
            at_slot_length: true,
            ..copy(&track, QualityTier::Mp3_320, 20, Claim::NumberAndTitle)
        };
        assert_eq!(
            vec![Judgement::Distinct],
            verdicts(&held, candidate),
            "the image keeps no claim from the track's file"
        );
    }

    // A packet an untrusted file states to end past the last timestamp.
    #[test]
    fn a_packet_ending_past_the_last_timestamp_cuts_the_decode() {
        let dir = tempfile::tempdir().expect("tempdir");
        let tone = write(
            dir.path(),
            "tone.wav",
            &wav(CD_RATE, 1, &melody(6, CD_RATE, 5.0)),
        );
        let stream = MediaSourceStream::new(
            Box::new(std::fs::File::open(&tone).expect("open the tone")),
            MediaSourceStreamOptions::default(),
        );
        let format = symphonia::default::get_probe()
            .probe(
                &Hint::new(),
                stream,
                FormatOptions::default(),
                MetadataOptions::default(),
            )
            .expect("the tone probes");
        let track = format
            .default_track(TrackType::Audio)
            .expect("an audio track");
        let params = track
            .codec_params
            .as_ref()
            .and_then(CodecParameters::audio)
            .expect("audio parameters");
        let mut decoder = symphonia::default::get_codecs()
            .make_audio_decoder(params, &AudioDecoderOptions::default())
            .expect("a decoder");
        let packet = Packet::new(
            track.id,
            Timestamp::new(i64::MAX - 10),
            Ticks::from(100_u64),
            Vec::<u8>::new(),
        );
        let mut decode = Decode::new(track.id, WHOLE);
        assert!(
            matches!(
                decode.take(Ok(Some(packet)), decoder.as_mut()),
                ControlFlow::Break(Err(Unprinted::Cut))
            ),
            "a packet whose end overflows stops the decode as a cut one, with no print"
        );
    }

    #[tokio::test]
    async fn a_file_stated_longer_than_the_longest_compared_is_never_printed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let over = copy(
            &dir.path().join("mix.flac"),
            QualityTier::Flac,
            LONGEST.as_secs() + 1,
            Claim::NumberAndTitle,
        );
        let under = copy(
            &dir.path().join("cut.flac"),
            QualityTier::Flac,
            60,
            Claim::NumberAndTitle,
        );
        let program = Program::new(PathBuf::from(ASKED));
        let heard = Listener::new(&program).hear(&over, &under).await;
        let asked =
            |copy: &SlotCopy| PathBuf::from(format!("{}.asked", copy.path.display())).exists();
        assert_eq!(
            (None, false, false),
            (heard, asked(&over), asked(&under)),
            "a pair holding a file past 15 minutes is never printed and relates to nothing"
        );
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        #[test]
        fn the_relation_read_from_the_other_file_is_reversed(
            longer in proptest::collection::vec(any::<u32>(), 300..700),
            start in 0_usize..100,
            short in 250_usize..300,
            flips in proptest::collection::vec((any::<usize>(), 0_u32..32), 0..400),
            jitter in 0_u64..2_000,
        ) {
            let mut shorter: Vec<u32> = longer.iter().skip(start).take(short).copied().collect();
            for (at, bit) in flips {
                let len = shorter.len();
                shorter[at % len] ^= 1 << bit;
            }
            let first = Fingerprint { items: longer };
            let second = Fingerprint { items: shorter };
            let stated = |print: &Fingerprint| {
                ITEM.mul_f64(to_f64(print.items.len() + LEAD_STEPS))
                    + Duration::from_millis(jitter)
            };
            let (a, b) = (
                Stated { print: &first, length: stated(&first) },
                Stated { print: &second, length: stated(&second) },
            );
            prop_assert_eq!(
                a.heard_against(b),
                b.heard_against(a).map(Heard::reversed),
                "the relation read from the other file is the reverse"
            );
        }
    }

    // OXP 'Swing Convention': '.m4a' partials with no moov atom, and other
    // files that hold no audio to decode.
    #[tokio::test]
    async fn a_file_with_no_audio_to_decode_answers_no_fingerprint() {
        let dir = tempfile::tempdir().expect("tempdir");
        let partial = [
            audio_fixtures::atom(b"ftyp", b"M4A \0\0\0\0M4A isom"),
            audio_fixtures::atom(b"mdat", &noise(4096)),
        ]
        .concat();
        let tone = melody(1, CD_RATE, 2.0);
        let cases: [(&str, Vec<u8>); 10] = [
            ("01 - Swing Convention.m4a", partial),
            ("empty.flac", Vec::new()),
            ("noise.mp3", noise(64 * 1024)),
            ("text.m4a", b"not audio at all".to_vec()),
            ("header-only.wav", wav(CD_RATE, 2, &[])[..20].to_vec()),
            ("no-channels.wav", wav(CD_RATE, 0, &[])),
            ("too-slow.wav", wav(4_000, 1, &tone)),
            ("too-fast.wav", wav(384_000, 1, &tone)),
            ("pretend-frames.flac", audio_fixtures::flac_stream()),
            ("three-frames.mp3", media_files::bare_mp3()),
        ];
        for (name, bytes) in cases {
            let path = write(dir.path(), name, &bytes);
            let mut out = Vec::new();
            answer(&path, WHOLE, &mut out)
                .await
                .expect("a file with no audio still answers");
            assert!(out.is_empty(), "{name} answers no fingerprint: {out:?}");
        }
    }

    #[tokio::test]
    async fn a_file_that_does_not_open_or_read_answers_an_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let gone = answer(&dir.path().join("gone.flac"), WHOLE, Vec::new()).await;
        assert!(
            matches!(gone, Err(AnswerError::Open(_))),
            "a missing file does not open: {gone:?}"
        );
        let folder = answer(dir.path(), WHOLE, Vec::new()).await;
        assert!(
            matches!(folder, Err(AnswerError::Read(_))),
            "a folder opens but does not read: {folder:?}"
        );
    }

    #[tokio::test]
    async fn a_childs_answer_reaches_the_caller_as_it_was() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (tone, answered) = tone_and_answer(dir.path()).await;
        let child = child_script(dir.path(), &format!("cat '{}'", answered.display()));
        let crossed = of(&stub(), &child, WHOLE).await;
        assert_eq!(
            Some(print(&tone, WHOLE).await),
            crossed,
            "the child's answer reads as the fingerprint it wrote"
        );
    }

    #[tokio::test]
    async fn a_child_that_fails_or_writes_past_a_fingerprint_gives_none() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (_tone, answered) = tone_and_answer(dir.path()).await;
        let cat = format!("cat '{}'", answered.display());
        let cases = [
            (
                "a child that exits with a failure",
                format!("{cat}; exit 3"),
                WHOLE,
            ),
            (
                "a child killed by a signal",
                format!("{cat}; kill -SEGV $$"),
                WHOLE,
            ),
            (
                "a child writing past the span's fingerprint",
                cat.clone(),
                SECOND,
            ),
            (
                "a form cut inside an item",
                r"printf 'CFP1\001\002'".to_owned(),
                WHOLE,
            ),
            (
                "another form",
                r"printf 'XXXX\001\002\003\004'".to_owned(),
                WHOLE,
            ),
            ("a form of no item", "printf CFP1".to_owned(), WHOLE),
            ("a child writing nothing", "exit 0".to_owned(), WHOLE),
        ];
        for (case, script, span) in cases {
            let child = child_script(dir.path(), &script);
            assert_eq!(
                None,
                of(&stub(), &child, span).await,
                "{case} gives no fingerprint"
            );
        }
    }

    // The paused clock moves to the timeout while the child's output is pending.
    #[tokio::test(start_paused = true)]
    async fn a_child_still_running_at_its_timeout_gives_no_fingerprint() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (_tone, answered) = tone_and_answer(dir.path()).await;
        let child = child_script(
            dir.path(),
            &format!("cat '{}'; exec sleep 120", answered.display()),
        );
        assert_eq!(
            None,
            of(&stub(), &child, WHOLE).await,
            "a child that wrote a fingerprint but has not ended gives none"
        );
    }

    #[tokio::test]
    async fn a_program_that_does_not_start_gives_no_fingerprint() {
        let dir = tempfile::tempdir().expect("tempdir");
        let tone = write(
            dir.path(),
            "tone.wav",
            &wav(CD_RATE, 1, &melody(6, CD_RATE, 5.0)),
        );
        let missing = Program::new(dir.path().join("no-such-ciderd"));
        assert_eq!(
            None,
            of(&missing, &tone, WHOLE).await,
            "a program that does not start gives no fingerprint"
        );
    }

    fn stub() -> Program {
        Program::new(PathBuf::from(STUB))
    }

    fn child_script(dir: &Path, script: &str) -> PathBuf {
        write(dir, "child.sh", script.as_bytes())
    }

    async fn tone_and_answer(dir: &Path) -> (PathBuf, PathBuf) {
        let tone = write(dir, "tone.wav", &wav(CD_RATE, 1, &melody(6, CD_RATE, 5.0)));
        let answered = dir.join("answer");
        let out = std::fs::File::create(&answered).expect("create the answer file");
        answer(&tone, WHOLE, out).await.expect("the tone answers");
        (tone, answered)
    }

    // Each file with the length in seconds its tags would state, decoded in
    // this process.
    async fn heard(first: (&Path, u64), second: (&Path, u64)) -> Option<Heard> {
        let (first_print, second_print) =
            (print(first.0, WHOLE).await, print(second.0, WHOLE).await);
        Stated {
            print: &first_print,
            length: Duration::from_secs(first.1),
        }
        .heard_against(Stated {
            print: &second_print,
            length: Duration::from_secs(second.1),
        })
    }

    fn copy(path: &Path, tier: QualityTier, seconds: u64, claim: Claim) -> SlotCopy {
        SlotCopy {
            path: path.to_path_buf(),
            tier,
            length: Some(Duration::from_secs(seconds)),
            audio: None,
            claim,
            recording: None,
            in_title_folder: true,
            size: 1_000,
            at_slot_length: false,
            image_of_slot: false,
            heard: BTreeMap::new(),
        }
    }

    fn verdicts(held: &SlotCopy, candidate: SlotCopy) -> Vec<Judgement> {
        judge(Some(held), vec![candidate], &music())
            .into_iter()
            .map(|judged| judged.judgement)
            .collect()
    }

    fn music() -> QualityProfile {
        let preferred_order = vec![QualityTier::Flac, QualityTier::Mp3_320];
        QualityProfile {
            name: "Music".to_owned(),
            media_type: MediaType::Music,
            allowed: preferred_order.iter().copied().collect::<BTreeSet<_>>(),
            cutoff: QualityTier::Flac,
            preferred_order,
            upgrade_allowed: false,
            language: ProfileLanguage::Any,
        }
    }

    fn mbid(raw: &str) -> MbId {
        MbId::try_from(raw).expect("a valid mbid")
    }

    fn near(covered: Duration, seconds: u64) -> bool {
        covered.abs_diff(Duration::from_secs(seconds)) < Duration::from_secs(1)
    }

    // A library file is decoded only in the ciderd child, which this crate
    // cannot spawn, so the fingerprints compared here are decoded in process.
    async fn print(path: &Path, span: Duration) -> Fingerprint {
        decoded(path, span)
            .await
            .expect("the decode completes")
            .expect("a fingerprint")
    }

    fn write(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, bytes).expect("write the file");
        path
    }

    fn wav(rate: u32, channels: u16, interleaved: &[f64]) -> Vec<u8> {
        media_files::wav(rate, channels, interleaved).expect("a WAV file")
    }

    fn stereo(mono: &[f64]) -> Vec<f64> {
        mono.iter()
            .flat_map(|&sample| [sample, sample * 0.8])
            .collect()
    }

    fn noise(len: usize) -> Vec<u8> {
        (0..len)
            .scan(0x2545_f491_u32, |state, _at| {
                *state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                Some((*state >> 24) as u8)
            })
            .collect()
    }

    fn pcm(sample: f64) -> i16 {
        (sample * f64::from(i16::MAX)).round() as i16
    }

    // A 16-bit FLAC stream of verbatim subframes in fixed blocks.
    fn flac_bytes(rate: u32, channels: usize, interleaved: &[f64]) -> Vec<u8> {
        let frames = interleaved.len() / channels;
        let info =
            (u64::from(rate) << 44) | (((channels - 1) as u64) << 41) | (15 << 36) | frames as u64;
        let block = (FLAC_BLOCK as u16).to_be_bytes();
        let streaminfo = [
            [0x80, 0, 0, 34].as_slice(),
            &block,
            &block,
            &[0; 6],
            &info.to_be_bytes(),
            &[0; 16],
        ];
        let frames = interleaved
            .chunks(FLAC_BLOCK * channels)
            .enumerate()
            .flat_map(|(number, block)| flac_frame(number, channels, block));
        b"fLaC"
            .iter()
            .copied()
            .chain(streaminfo.concat())
            .chain(frames)
            .collect()
    }

    fn flac_frame(number: usize, channels: usize, block: &[f64]) -> Vec<u8> {
        let len = block.len() / channels;
        let mut frame = vec![0xFF, 0xF8, 0x70, (((channels - 1) as u8) << 4) | 0x08];
        frame.extend(utf8_number(number as u32));
        frame.extend(((len - 1) as u16).to_be_bytes());
        frame.push(crc8(&frame));
        for channel in 0..channels {
            frame.push(0x02);
            frame.extend(
                block
                    .iter()
                    .skip(channel)
                    .step_by(channels)
                    .flat_map(|&sample| pcm(sample).to_be_bytes()),
            );
        }
        let crc = crc16(&frame);
        frame.extend(crc.to_be_bytes());
        frame
    }

    fn utf8_number(number: u32) -> Vec<u8> {
        let low = |shift: u32| 0x80 | ((number >> shift) & 0x3F) as u8;
        match number {
            0..0x80 => vec![number as u8],
            0x80..0x800 => vec![0xC0 | (number >> 6) as u8, low(0)],
            _ => vec![0xE0 | (number >> 12) as u8, low(6), low(0)],
        }
    }

    fn crc8(bytes: &[u8]) -> u8 {
        bytes.iter().fold(0_u8, |crc, &byte| {
            (0..8).fold(crc ^ byte, |crc, _bit| {
                if crc & 0x80 == 0 {
                    crc << 1
                } else {
                    (crc << 1) ^ 0x07
                }
            })
        })
    }

    fn crc16(bytes: &[u8]) -> u16 {
        bytes.iter().fold(0_u16, |crc, &byte| {
            (0..8).fold(crc ^ (u16::from(byte) << 8), |crc, _bit| {
                if crc & 0x8000 == 0 {
                    crc << 1
                } else {
                    (crc << 1) ^ 0x8005
                }
            })
        })
    }
}
