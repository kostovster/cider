//! How long a video file really is, and the landing a far shorter one is
//! refused.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::path::Path;
use std::time::Duration;

use cider_common::redact;
use cider_core::{LengthRefusal, Movie, QualityProfile};

use crate::error::ImportError;
use crate::fs::{self, FileOpError};
use crate::settle::fingerprint::Program;
use crate::settle::video::{self, VideoRow};
use crate::settle::{self, child};
use crate::weigh::{Supersession, Take};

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

impl Unmeasured {
    /// Whether the child ran past its time, as one asked about a file on a disk
    /// that does not answer does.
    #[must_use]
    pub const fn ran_out_of_time(&self) -> bool {
        matches!(self, Self::Child(child::Failure::TimedOut))
    }

    // The child ended by itself, so the disk answered it.
    const fn is_answered_by_the_disk(&self) -> bool {
        matches!(self, Self::Child(child::Failure::Exited(_)))
    }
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

/// The runtime a downloaded file of `movie` is held to; `None` when none is
/// stored.
#[must_use]
pub fn stored_runtime(movie: &Movie) -> Option<Duration> {
    movie
        .runtime_minutes
        .filter(|minutes| 0 < *minutes)
        .map(|minutes| Duration::from_mins(u64::from(minutes)))
}

/// Whether every file of `held` a better copy would replace states its length.
///
/// Where one does not, the import refuses a copy cider chose, but for a movie
/// with a stored runtime. A file gone from the disk counts as stating one, for a
/// copy is held to nothing by it.
///
/// # Errors
/// [`ImportError::MeasureLength`] when a file could not be asked.
pub async fn held_files_state_theirs<Row>(
    program: Option<&Program>,
    profile: &QualityProfile,
    held: &[Row],
) -> Result<bool, ImportError>
where
    Row: VideoRow,
{
    let ruler = Ruler {
        program,
        runtime: None,
    };
    for row in held {
        let path = Path::new(row.path());
        if !video::gives_way(profile, row) {
            continue;
        }
        if !settle::states_a_length(path) {
            return Ok(false);
        }
        match ruler.length_of(path).await {
            Ok(Some(_length)) => {}
            Ok(None) => return Ok(false),
            Err(err) if is_gone(path, &err).await => {}
            Err(err) => return Err(err),
        }
    }
    Ok(true)
}

// A stat has no time limit, so the file is looked for only where the disk just
// answered the child.
async fn is_gone(path: &Path, failure: &ImportError) -> bool {
    matches!(failure, ImportError::MeasureLength { source, .. } if source.is_answered_by_the_disk())
        && matches!(fs::identity(path).await, Ok(None))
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

// What a landing's file is held to: a film's stored runtime, or without one what
// the landing takes from the held files. With no program nothing that needs a
// length lands.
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
        Row: Sync,
    {
        let takes = on_disk(&supersession.takes).await?;
        if self.runtime.is_none() && takes.is_empty() {
            return Ok(());
        }
        let measured = Measured {
            file: self.length_of(source).await?,
            held_to: match self.runtime {
                Some(runtime) => HeldTo::Runtime(runtime),
                None => HeldTo::Leaves {
                    count: supersession.leaves,
                    shares: self.shares_of(&takes).await?,
                },
            },
            replaces: !takes.is_empty(),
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

    async fn shares_of(&self, takes: &[&Take]) -> Result<Vec<Share>, ImportError> {
        let mut shares = Vec::with_capacity(takes.len());
        for take in takes {
            let length = self.length_of(&take.path).await?;
            shares.push(Share {
                leaves: take.leaves.clone(),
                length: length.and_then(|length| split(length, take.made_for)),
            });
        }
        Ok(shares)
    }
}

// A file already gone from the disk is no loss, so it holds the landing to
// nothing.
async fn on_disk(takes: &[Take]) -> Result<Vec<&Take>, ImportError> {
    let mut on_disk = Vec::new();
    for take in takes {
        if fs::identity(&take.path).await?.is_some() {
            on_disk.push(take);
        }
    }
    Ok(on_disk)
}

// A held file's length for each of the leaves the landing takes from it, `None`
// when the file states none.
#[derive(Debug, Clone)]
struct Share {
    leaves: BTreeSet<i64>,
    length: Option<Duration>,
}

#[derive(Debug, Clone)]
enum HeldTo {
    Runtime(Duration),
    // All `count` leaves of the landing, each as long as the longest share it is
    // taken from; one with no known share counts as the mean of the others.
    Leaves { count: usize, shares: Vec<Share> },
}

impl HeldTo {
    fn expected(&self) -> Option<Duration> {
        let (count, shares) = match self {
            Self::Runtime(runtime) => return Some(*runtime),
            Self::Leaves { count, shares } => (*count, shares),
        };
        let mut longest: BTreeMap<i64, Duration> = BTreeMap::new();
        for (share, length) in shares
            .iter()
            .filter_map(|share| share.length.map(|length| (share, length)))
        {
            for leaf in &share.leaves {
                let known = longest.entry(*leaf).or_default();
                *known = length.max(*known);
            }
        }
        longest
            .values()
            .try_fold(Duration::ZERO, |sum, length| sum.checked_add(*length))
            .zip(u32::try_from(count).ok())
            .and_then(|(sum, count)| sum.checked_mul(count))
            .and_then(|sum| split(sum, longest.len()))
    }

    fn is_known(&self) -> bool {
        match self {
            Self::Runtime(_) => true,
            Self::Leaves { shares, .. } => shares.iter().all(|share| share.length.is_some()),
        }
    }
}

// `None` for no parts.
fn split(length: Duration, parts: usize) -> Option<Duration> {
    u32::try_from(parts)
        .ok()
        .and_then(|parts| length.checked_div(parts))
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
    use std::collections::BTreeSet;
    use std::time::Duration;

    use cider_core::LengthRefusal;
    use proptest::prelude::*;

    use super::{HeldTo, Measured, Share, from_wire, split};

    const CASES: u32 = 8_192;
    const LONGEST_MS: u64 = 12 * 60 * 60 * 1_000;
    const MOST_EPISODES: usize = 4;
    // Every number of episodes a file of a case is made for divides it.
    const PARTS: u64 = 12;

    // A held file made for `made_for` episodes, of which the copy takes `taken`.
    #[derive(Debug, Clone)]
    struct HeldFile {
        taken: BTreeSet<i64>,
        made_for: usize,
        length: Option<u64>,
    }

    // A copy landing on `episodes` episodes, numbered from 0.
    #[derive(Debug, Clone)]
    struct Case {
        file: Option<u64>,
        runtime: Option<u64>,
        episodes: usize,
        held: Vec<HeldFile>,
        is_picked: bool,
    }

    impl Case {
        fn refusal(&self) -> Option<LengthRefusal> {
            Measured {
                file: self.file.map(Duration::from_millis),
                held_to: self.runtime.map_or_else(
                    || HeldTo::Leaves {
                        count: self.episodes,
                        shares: self
                            .held
                            .iter()
                            .map(|held| Share {
                                leaves: held.taken.clone(),
                                length: held
                                    .length
                                    .map(Duration::from_millis)
                                    .and_then(|length| split(length, held.made_for)),
                            })
                            .collect(),
                    },
                    |runtime| HeldTo::Runtime(Duration::from_millis(runtime)),
                ),
                replaces: !self.held.is_empty(),
                is_picked: self.is_picked,
            }
            .refusal()
        }

        // The longest a held file is for `episode`, in twelfths of a millisecond.
        fn known_length(&self, episode: i64) -> Option<u64> {
            self.held
                .iter()
                .filter(|held| held.taken.contains(&episode))
                .filter_map(|held| {
                    let made_for = u64::try_from(held.made_for).ok()?;
                    held.length.map(|length| length * PARTS / made_for)
                })
                .max()
        }

        // Twice the file below the sum over every episode, an unknown one being
        // the mean of the known ones: both sides times the count of those.
        fn is_too_short(&self) -> bool {
            let known: Vec<u64> = (0..)
                .take(self.episodes)
                .filter_map(|episode| self.known_length(episode))
                .collect();
            let count = |of: usize| u64::try_from(of).unwrap_or(u64::MAX);
            match (self.file, self.runtime) {
                (None, _) => false,
                (Some(file), Some(runtime)) => 2 * file < runtime,
                (Some(file), None) => {
                    2 * file * PARTS * count(known.len())
                        < known.iter().sum::<u64>() * count(self.episodes)
                }
            }
        }

        fn unstated(&self) -> Option<LengthRefusal> {
            match (self.file, self.runtime) {
                (None, _) => Some(LengthRefusal::Unstated),
                (Some(_), None) if self.held.iter().any(|held| held.length.is_none()) => {
                    Some(LengthRefusal::HeldUnstated)
                }
                (Some(_), _) => None,
            }
        }
    }

    fn length() -> impl Strategy<Value = Option<u64>> {
        proptest::option::weighted(0.8, 1..=LONGEST_MS)
    }

    fn held_file(episodes: usize) -> impl Strategy<Value = HeldFile> {
        let numbers: Vec<i64> = (0..).take(episodes).collect();
        (
            proptest::sample::subsequence(numbers, 1..=episodes),
            1..=MOST_EPISODES,
            length(),
        )
            .prop_map(|(taken, named, length)| HeldFile {
                made_for: named.max(taken.len()),
                taken: taken.into_iter().collect(),
                length,
            })
    }

    fn cases() -> impl Strategy<Value = Case> {
        (1..=MOST_EPISODES).prop_flat_map(|episodes| {
            (
                length(),
                proptest::option::of(1..=LONGEST_MS),
                proptest::collection::vec(held_file(episodes), 0..4),
                any::<bool>(),
            )
                .prop_map(move |(file, runtime, held, is_picked)| Case {
                    file,
                    runtime,
                    episodes,
                    held,
                    is_picked,
                })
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
