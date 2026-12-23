//! How long a video file really is, and the landing a far shorter one is
//! refused.

use std::io::{self, Write};
use std::path::Path;
use std::time::Duration;

use cider_common::redact;
use cider_core::LengthRefusal;

use crate::error::ImportError;
use crate::fs::{self, FileOpError};
use crate::settle::fingerprint::Program;
use crate::settle::video::VideoRow;
use crate::settle::{self, child};
use crate::weigh::Supersession;

/// The `ciderd` subcommand that reads a video file's length in a child
/// process, as `media-length -- <file>`.
pub const SUBCOMMAND: &str = "media-length";

// The digits of the longest count of milliseconds a `u64` holds.
const MAX_ANSWER_BYTES: u64 = 20;
const SECONDS_PER_MINUTE: u64 = 60;

/// Why a video file's length was not answered.
#[derive(Debug, thiserror::Error)]
pub enum AnswerError {
    #[error("the video file's length did not read")]
    Read(#[from] FileOpError),
    #[error("the length did not write")]
    Write(#[source] io::Error),
}

/// Why cider could not ask a video file for its length. It says nothing of the
/// file.
#[derive(Debug, thiserror::Error)]
pub enum Unmeasured {
    #[error("ciderd's own path did not read when it started")]
    NoProgram,
    #[error(transparent)]
    Child(child::Failure),
}

/// The length the video file at `path` states, read by `program` in a child
/// process; `None` when it states none cider reads or breaks its reader.
///
/// # Errors
/// [`Unmeasured::Child`] when the child does not start, does not end within
/// 30 s or cannot read the file's bytes.
pub async fn of(program: &Program, path: &Path) -> Result<Option<Duration>, Unmeasured> {
    let answered = program
        .ask(SUBCOMMAND, &[], path, MAX_ANSWER_BYTES)
        .await
        .and_then(|output| from_wire(&output));
    match answered {
        Ok(length) => Ok(length),
        Err(failure) if failure.is_of_the_file() => {
            tracing::warn!(
                file = %redact::log_excerpt(&path.to_string_lossy()),
                error = %failure,
                "a video file broke the reader of its length; it states none",
            );
            Ok(None)
        }
        Err(failure) => Err(Unmeasured::Child(failure)),
    }
}

/// Writes the length the video file at `path` states to `out`, in
/// milliseconds, or nothing when it states none cider reads.
///
/// # Errors
/// When the file's bytes do not read, the read does not complete or `out` does
/// not take the bytes.
pub async fn answer<W>(path: &Path, mut out: W) -> Result<(), AnswerError>
where
    W: Write,
{
    let length = settle::stated_length(path).await?;
    let written = length.map_or_else(String::new, |length| length.as_millis().to_string());
    out.write_all(written.as_bytes())
        .and_then(|()| out.flush())
        .map_err(AnswerError::Write)
}

fn from_wire(output: &[u8]) -> Result<Option<Duration>, child::Failure> {
    if output.is_empty() {
        return Ok(None);
    }
    std::str::from_utf8(output)
        .ok()
        .and_then(|digits| digits.parse().ok())
        .map(Duration::from_millis)
        .map(Some)
        .ok_or(child::Failure::Malformed)
}

// What a landing's file is held to: a film's stored runtime, or without one the
// files the landing replaces. With no program nothing that needs a length lands.
#[derive(Debug, Clone, Copy)]
pub struct Ruler<'a> {
    pub program: Option<&'a Program>,
    pub runtime: Option<Duration>,
}

impl Ruler<'_> {
    pub async fn admit<Row>(
        &self,
        source: &Path,
        supersession: &Supersession<Row>,
        is_picked: bool,
    ) -> Result<(), ImportError>
    where
        Row: VideoRow,
    {
        let replaced = Replaced::on_disk(supersession).await?;
        if self.runtime.is_none() && replaced.is_empty() {
            return Ok(());
        }
        let measured = Measured {
            file: self.length_of(source).await?,
            held_to: match self.runtime {
                Some(runtime) => HeldTo::Runtime(runtime),
                None => HeldTo::Replaced(self.lengths_of(&replaced).await?),
            },
            replaces: !replaced.is_empty(),
            is_picked,
        };
        measured.refusal().map_or(Ok(()), |refusal| {
            Err(ImportError::LengthRefused {
                path: source.display().to_string(),
                refusal,
            })
        })
    }

    async fn length_of(&self, path: &Path) -> Result<Option<Duration>, ImportError> {
        let length = match self.program {
            Some(program) => of(program, path).await,
            None => Err(Unmeasured::NoProgram),
        };
        length.map_err(|source| ImportError::MeasureLength {
            path: path.display().to_string(),
            source,
        })
    }

    async fn lengths_of(
        &self,
        replaced: &[Replaced<'_>],
    ) -> Result<Vec<Option<Duration>>, ImportError> {
        let mut lengths = Vec::with_capacity(replaced.len());
        for held in replaced {
            let length = self.length_of(held.path).await?;
            lengths.push(length.map(|length| held.share(length)));
        }
        Ok(lengths)
    }
}

// A held file the landing takes `taken` of its `backed` leaves from.
struct Replaced<'a> {
    path: &'a Path,
    taken: u32,
    backed: u32,
}

impl<'a> Replaced<'a> {
    // A file already gone from the disk is no loss, so it holds the landing to
    // nothing.
    async fn on_disk<Row>(supersession: &'a Supersession<Row>) -> Result<Vec<Self>, ImportError>
    where
        Row: VideoRow,
    {
        let whole = supersession.superseded.iter().map(|row| Self {
            path: Path::new(row.path()),
            taken: 1,
            backed: 1,
        });
        let shared = supersession.unlinked.iter().map(|unlinked| Self {
            path: Path::new(unlinked.row.path()),
            taken: unlinked.taken(),
            backed: unlinked.backed(),
        });
        let mut on_disk = Vec::new();
        for held in whole.chain(shared) {
            if fs::identity(held.path).await?.is_some() {
                on_disk.push(held);
            }
        }
        Ok(on_disk)
    }

    // A file of several episodes stands for each of them in equal parts.
    fn share(&self, length: Duration) -> Duration {
        length
            .checked_div(self.backed)
            .and_then(|part| part.checked_mul(self.taken))
            .unwrap_or(length)
    }
}

#[derive(Debug, Clone)]
enum HeldTo {
    Runtime(Duration),
    // `None` for a file that states no length.
    Replaced(Vec<Option<Duration>>),
}

impl HeldTo {
    fn expected(&self) -> Option<Duration> {
        match self {
            Self::Runtime(runtime) => Some(*runtime),
            Self::Replaced(lengths) => lengths.iter().flatten().max().copied(),
        }
    }

    fn is_known(&self) -> bool {
        match self {
            Self::Runtime(_) => true,
            Self::Replaced(lengths) => lengths.iter().all(Option::is_some),
        }
    }
}

#[derive(Debug, Clone)]
struct Measured {
    file: Option<Duration>,
    held_to: HeldTo,
    replaces: bool,
    is_picked: bool,
}

impl Measured {
    // Less than half as long is refused whoever chose the copy; a length no file
    // states only keeps a copy cider chose from replacing one.
    fn refusal(&self) -> Option<LengthRefusal> {
        let too_short = self
            .file
            .zip(self.held_to.expected())
            .filter(|(file, expected)| is_far_shorter(*file, *expected))
            .map(|(file, expected)| LengthRefusal::TooShort {
                minutes: file.as_secs() / SECONDS_PER_MINUTE,
                of_minutes: expected.as_secs().div_ceil(SECONDS_PER_MINUTE),
            });
        let unstated = if self.file.is_none() {
            Some(LengthRefusal::Unstated)
        } else if self.held_to.is_known() {
            None
        } else {
            Some(LengthRefusal::HeldUnstated)
        };
        too_short.or_else(|| unstated.filter(|_refusal| self.replaces && !self.is_picked))
    }
}

fn is_far_shorter(file: Duration, expected: Duration) -> bool {
    file.checked_mul(2).is_some_and(|twice| twice < expected)
}

#[cfg(test)]
mod test {
    use std::time::Duration;

    use cider_core::LengthRefusal;
    use proptest::prelude::*;

    use super::{HeldTo, Measured, from_wire};

    const CASES: u32 = 8_192;
    const LONGEST_MS: u64 = 12 * 60 * 60 * 1_000;

    #[derive(Debug, Clone)]
    struct Case {
        file: Option<u64>,
        runtime: Option<u64>,
        held: Vec<Option<u64>>,
        is_picked: bool,
    }

    impl Case {
        fn refusal(&self) -> Option<LengthRefusal> {
            Measured {
                file: self.file.map(Duration::from_millis),
                held_to: self.runtime.map_or_else(
                    || {
                        HeldTo::Replaced(
                            self.held
                                .iter()
                                .map(|held| held.map(Duration::from_millis))
                                .collect(),
                        )
                    },
                    |runtime| HeldTo::Runtime(Duration::from_millis(runtime)),
                ),
                replaces: !self.held.is_empty(),
                is_picked: self.is_picked,
            }
            .refusal()
        }

        fn expected(&self) -> Option<u64> {
            self.runtime
                .or_else(|| self.held.iter().copied().flatten().max())
        }

        fn is_too_short(&self) -> bool {
            matches!(
                (self.file, self.expected()),
                (Some(file), Some(expected)) if 2 * file < expected
            )
        }

        fn unstated(&self) -> Option<LengthRefusal> {
            match (self.file, self.runtime) {
                (None, _) => Some(LengthRefusal::Unstated),
                (Some(_), None) if self.held.contains(&None) => Some(LengthRefusal::HeldUnstated),
                (Some(_), _) => None,
            }
        }
    }

    fn cases() -> impl Strategy<Value = Case> {
        let length = || proptest::option::weighted(0.8, 1..=LONGEST_MS);
        (
            length(),
            proptest::option::of(1..=LONGEST_MS),
            proptest::collection::vec(length(), 0..4),
            any::<bool>(),
        )
            .prop_map(|(file, runtime, held, is_picked)| Case {
                file,
                runtime,
                held,
                is_picked,
            })
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(CASES))]

        #[test]
        fn a_file_is_too_short_exactly_below_half_of_what_it_is_held_to(case in cases()) {
            let refused = matches!(case.refusal(), Some(LengthRefusal::TooShort { .. }));
            prop_assert_eq!(case.is_too_short(), refused, "whoever chose it, held or not");
        }

        #[test]
        fn an_unstated_length_refuses_only_a_copy_cider_chose_and_blames_the_file_that_lacks_it(
            case in cases(),
        ) {
            let refusal = case
                .refusal()
                .filter(|refusal| !matches!(refusal, LengthRefusal::TooShort { .. }));
            let applies = !case.is_too_short() && !case.is_picked && !case.held.is_empty();
            prop_assert_eq!(
                case.unstated().filter(|_unstated| applies),
                refusal,
                "a pick, and a title holding nothing, take such a file",
            );
        }

        #[test]
        fn a_refusal_never_reads_as_half_or_more(case in cases()) {
            if let Some(LengthRefusal::TooShort { minutes, of_minutes }) = case.refusal() {
                prop_assert!(2 * minutes < of_minutes, "{} of {}", minutes, of_minutes);
            }
        }

        #[test]
        fn any_answer_of_the_child_reads_as_a_length_or_a_fault(
            output in proptest::collection::vec(any::<u8>(), 0..24),
        ) {
            let written = std::str::from_utf8(&output).ok().and_then(|text| text.parse().ok());
            prop_assert_eq!(
                (output.is_empty(), written.map(Duration::from_millis)),
                (
                    matches!(from_wire(&output), Ok(None)),
                    from_wire(&output).ok().flatten(),
                ),
            );
        }
    }
}
