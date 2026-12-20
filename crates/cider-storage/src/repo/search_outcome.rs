//! How one search of a movie, episode, season pack or album ended, as an
//! `activity_event` row of kind `search_outcome` keeps it.
//!
//! Its `reason` is [`SearchOutcomeReason::as_str`]; its bounded `detail` JSON
//! holds release counts, sample titles, the release a grab picked and the
//! sources the search missed, each cut to fit the 2048-character CHECK.

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::error::StorageError;
use crate::pool::Pool;

use super::activity_event::{ActivitySubject, StoredSearchOutcome};

/// The most refused release titles one outcome keeps.
pub const SAMPLE_TITLES: usize = 5;

/// The most characters of a release title one outcome keeps, before the `…`
/// that marks a cut.
pub const SAMPLE_TITLE_CHARS: usize = 120;

/// The most source names one outcome keeps.
pub const SOURCES_KEPT: usize = 5;

/// A search that found nothing while it missed sources counts its empty cycle
/// once this many searches of the item right before it missed sources too.
pub const MISSED_SEARCHES_BEFORE_COUNTING: i64 = 2;

const TRUNCATION_MARKER: char = '…';

/// Why one search of a target ended as it did: the stored `reason` code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchOutcomeReason {
    /// A release was picked and sent to the download client.
    Grabbed,
    /// The indexers returned no release.
    NoResults,
    /// Every release found was refused as not the target.
    AllIdentityRejected,
    /// Releases were named for the target, but none could be confirmed to be
    /// it: their file lists did not hold it or could not be read.
    Unconfirmed,
    /// Releases were found, but every one was refused for its quality, its
    /// language or its files.
    AllRefused,
    /// Every release accepted as the target is blocklisted.
    AllBlocklisted,
    /// Every acceptable release was already judged for the target.
    AllJudged,
    /// Every acceptable release is sent over a transport no usable download
    /// client takes.
    NoCapableClient,
    /// The movie's availability gate held it; no indexer was asked.
    AvailabilityBlocked,
    /// Every source the search would have asked sat out, some of them until a
    /// wait passes, so none was asked.
    SourcesUnavailable,
    /// The search itself failed.
    SearchError,
    /// A release was picked, but sending it to the download client failed.
    GrabError,
    /// A release was picked, but the target stopped being wanted during the
    /// search, so it was not grabbed.
    UnwantedMidSearch,
    /// A manual search-missing run spent its time budget before reaching the
    /// target.
    Unreached,
}

impl SearchOutcomeReason {
    /// The stored `reason` code.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Grabbed => "grabbed",
            Self::NoResults => "no_results",
            Self::AllIdentityRejected => "all_identity_rejected",
            Self::Unconfirmed => "unconfirmed",
            Self::AllRefused => "all_refused",
            Self::AllBlocklisted => "all_blocklisted",
            Self::AllJudged => "all_judged",
            Self::NoCapableClient => "no_capable_client",
            Self::AvailabilityBlocked => "availability_blocked",
            Self::SourcesUnavailable => "sources_unavailable",
            Self::SearchError => "search_error",
            Self::GrabError => "grab_error",
            Self::UnwantedMidSearch => "unwanted_mid_search",
            Self::Unreached => "unreached",
        }
    }

    /// The reason a stored `reason` code names.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] for a code no reason has.
    pub fn parse(code: &str) -> Result<Self, StorageError> {
        [
            Self::Grabbed,
            Self::NoResults,
            Self::AllIdentityRejected,
            Self::Unconfirmed,
            Self::AllRefused,
            Self::AllBlocklisted,
            Self::AllJudged,
            Self::NoCapableClient,
            Self::AvailabilityBlocked,
            Self::SourcesUnavailable,
            Self::SearchError,
            Self::GrabError,
            Self::UnwantedMidSearch,
            Self::Unreached,
        ]
        .into_iter()
        .find(|reason| reason.as_str() == code)
        .ok_or_else(|| {
            StorageError::MalformedData(format!(
                "activity_event.reason: unknown search outcome {code:?}"
            ))
        })
    }
}

/// How one search of a target ended, with what it found.
///
/// `candidates` counts the releases the search returned for the target. A
/// release title read back from storage is the bounded one: at most
/// [`SAMPLE_TITLE_CHARS`] characters plus `…`, with no control, bidi,
/// zero-width, filler, tag or other invisible format character;
/// `sample_titles` holds at most [`SAMPLE_TITLES`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetSearchOutcome {
    /// `release_title` was picked from `candidates` releases and grabbed.
    Grabbed {
        /// Releases the search returned.
        candidates: u32,
        /// The grabbed release's title.
        release_title: String,
    },
    /// The indexers returned no release.
    NoResults,
    /// Every one of `candidates` releases was refused as not the target.
    AllIdentityRejected {
        /// Releases the search returned.
        candidates: u32,
        /// A few of the refused titles, in the search's order.
        sample_titles: Vec<String>,
    },
    /// Some of `candidates` releases were named for the target, but none could
    /// be confirmed to be it: their file lists did not hold it or could not be
    /// read.
    Unconfirmed {
        /// Releases the search returned.
        candidates: u32,
    },
    /// Every one of `candidates` releases was refused for its quality, its
    /// language or its files.
    AllRefused {
        /// Releases the search returned.
        candidates: u32,
    },
    /// Every release accepted as the target is blocklisted.
    AllBlocklisted {
        /// Releases the search returned.
        candidates: u32,
    },
    /// Every acceptable release was already judged for the target.
    AllJudged {
        /// Releases the search returned.
        candidates: u32,
    },
    /// Every acceptable release is sent over a transport no usable download
    /// client takes.
    NoCapableClient {
        /// Releases the search returned.
        candidates: u32,
    },
    /// The movie's availability gate held it; no indexer was asked.
    AvailabilityBlocked,
    /// Every source the search would have asked sat out, so none was asked;
    /// `sources` names the ones whose wait passes.
    SourcesUnavailable {
        /// The sources that sat out until a wait passes.
        sources: SourceNames,
    },
    /// The search itself failed.
    SearchError,
    /// `release_title` was picked, but sending it to the download client failed.
    GrabError {
        /// Releases the search returned.
        candidates: u32,
        /// The picked release's title.
        release_title: String,
    },
    /// `release_title` was picked, but the target stopped being wanted during
    /// the search.
    UnwantedMidSearch {
        /// Releases the search returned.
        candidates: u32,
        /// The picked release's title.
        release_title: String,
    },
    /// A manual search-missing run spent its budget before reaching the target.
    Unreached,
}

/// The names of the sources a search missed: at most [`SOURCES_KEPT`],
/// each bounded like a stored release title, in the order first given.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SourceNames(Vec<String>);

impl SourceNames {
    /// The first [`SOURCES_KEPT`] distinct names of `names`, each bounded.
    #[must_use]
    pub fn new<I, S>(names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut kept: Vec<String> = Vec::new();
        for name in names {
            let name = bounded_title(name.as_ref());
            if kept.len() == SOURCES_KEPT {
                break;
            }
            if !kept.contains(&name) {
                kept.push(name);
            }
        }
        Self(kept)
    }

    /// The names, in the order first given.
    #[must_use]
    pub fn names(&self) -> &[String] {
        &self.0
    }

    /// Whether no source is named.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// How one search of a target ended, and the sources it missed.
///
/// A missed source sat out until a wait passes, or was asked and ran out of
/// time or rate limited the search. Only a search that found nothing keeps
/// them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchEnd {
    outcome: TargetSearchOutcome,
    missed: SourceNames,
}

impl SearchEnd {
    /// `outcome` with the sources it `missed`, kept only when it found nothing.
    #[must_use]
    pub fn new(outcome: TargetSearchOutcome, missed: SourceNames) -> Self {
        let missed = if outcome.found_nothing() {
            missed
        } else {
            SourceNames::default()
        };
        Self { outcome, missed }
    }

    /// How the search ended.
    #[must_use]
    pub const fn outcome(&self) -> &TargetSearchOutcome {
        &self.outcome
    }

    /// The sources a search that found nothing missed; empty for any other.
    #[must_use]
    pub const fn missed(&self) -> &SourceNames {
        &self.missed
    }

    pub(crate) fn into_stored(
        self,
        subject: ActivitySubject,
        at: Timestamp,
    ) -> StoredSearchOutcome {
        StoredSearchOutcome {
            subject,
            at,
            outcome: self.outcome,
            missed: self.missed,
        }
    }

    /// How the search weighs on its item's empty-search count, or `None` when
    /// it neither counts nor resets anything.
    #[must_use]
    pub fn cycle(&self) -> Option<SearchCycle> {
        match &self.outcome {
            TargetSearchOutcome::SourcesUnavailable { .. } => Some(SearchCycle::SourcesUnavailable),
            outcome if outcome.found_nothing() => Some(if self.missed.is_empty() {
                SearchCycle::Empty
            } else {
                SearchCycle::EmptyMissingSources
            }),
            _ => None,
        }
    }

    /// Whether a stored outcome of `reason` and `detail` ended the same way:
    /// the same reason, naming the same sources.
    pub(crate) fn ends_like(&self, reason: &str, detail: Option<&str>) -> bool {
        if reason != self.outcome.reason().as_str() {
            return false;
        }
        let stored: StoredDetail = match detail.map(serde_json::from_str).transpose() {
            Ok(stored) => stored.unwrap_or_default(),
            Err(_) => return false,
        };
        let named = match &self.outcome {
            TargetSearchOutcome::SourcesUnavailable { sources } => (sources, stored.sources),
            _ => (&self.missed, stored.missed_sources),
        };
        named.0.names() == named.1.as_slice()
    }

    /// The bounded `detail` JSON to store, or `None` when the outcome carries
    /// nothing beyond its reason.
    ///
    /// # Errors
    /// [`StorageError::Json`] if the detail cannot be encoded.
    pub(crate) fn encode_detail(&self) -> Result<Option<String>, StorageError> {
        let mut detail = self.outcome.detail();
        if !self.missed.is_empty() {
            detail
                .get_or_insert_default()
                .missed_sources
                .clone_from(&self.missed.0);
        }
        detail
            .map(|detail| serde_json::to_string(&detail))
            .transpose()
            .map_err(StorageError::from)
    }

    /// The search end a stored `reason` code and `detail` JSON describe.
    ///
    /// # Errors
    /// [`StorageError::MalformedData`] for an unknown reason or a detail that
    /// lacks a field the reason needs, [`StorageError::Json`] for a detail that
    /// does not parse.
    pub(crate) fn decode(reason: &str, detail: Option<&str>) -> Result<Self, StorageError> {
        let reason = SearchOutcomeReason::parse(reason)?;
        let mut detail: StoredDetail = detail
            .map(serde_json::from_str)
            .transpose()?
            .unwrap_or_default();
        let missed = SourceNames::new(std::mem::take(&mut detail.missed_sources));
        Ok(Self::new(
            TargetSearchOutcome::from_parts(reason, detail)?,
            missed,
        ))
    }
}

impl From<TargetSearchOutcome> for SearchEnd {
    fn from(outcome: TargetSearchOutcome) -> Self {
        Self::new(outcome, SourceNames::default())
    }
}

/// How one loop search of an item weighs on the item's count of searches that
/// found nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SearchCycle {
    /// It found nothing and missed no source: one more empty cycle.
    Empty,
    /// It found nothing while it missed sources: an empty cycle once the
    /// [`MISSED_SEARCHES_BEFORE_COUNTING`] searches before it missed sources
    /// too.
    EmptyMissingSources,
    /// No source it would have asked could be asked: no empty cycle.
    SourcesUnavailable,
}

impl SearchCycle {
    /// How a pass of several searches of one item weighs, this search's and
    /// `other`'s: empty only when both were, missing sources when either did.
    #[must_use]
    pub fn and(self, other: Self) -> Self {
        self.max(other)
    }

    const fn code(self) -> &'static str {
        match self {
            Self::Empty => cycle_code!(Empty),
            Self::EmptyMissingSources => cycle_code!(EmptyMissingSources),
            Self::SourcesUnavailable => cycle_code!(SourcesUnavailable),
        }
    }
}

// Each cycle's code, spelled once for the enum and the counting statement alike.
macro_rules! cycle_code {
    (Empty) => {
        "empty"
    };
    (EmptyMissingSources) => {
        "empty_missing_sources"
    };
    (SourcesUnavailable) => {
        "sources_unavailable"
    };
}
use cycle_code;

/// The library rows whose empty-search counts a loop search weighs.
#[derive(Debug, Clone, Copy)]
pub(crate) enum CycleItems {
    Seasons,
    Albums,
}

// The counting rule, written once for the seasons and the albums.
macro_rules! note_search_cycle_sql {
    ($table:literal) => {
        concat!(
            "UPDATE ",
            $table,
            " SET empty_search_cycles = empty_search_cycles + CASE ?2 WHEN '",
            cycle_code!(Empty),
            "' THEN 1 WHEN '",
            cycle_code!(EmptyMissingSources),
            "' THEN missed_source_searches >= ?3 ELSE 0 END,
                  missed_source_searches = CASE ?2 WHEN '",
            cycle_code!(Empty),
            "' THEN 0 ELSE MIN(missed_source_searches + 1, ?3) END
              WHERE id IN (SELECT value FROM json_each(?1))"
        )
    };
}

/// Weigh one more loop search of each of the `items` rows `ids` on its
/// empty-search count, as `cycle` says.
///
/// # Errors
/// [`StorageError::Json`] if the ids cannot be encoded, or
/// [`StorageError::Query`] on a query failure.
pub(crate) async fn note_search_cycle(
    pool: &Pool,
    items: CycleItems,
    ids: &[i64],
    cycle: SearchCycle,
) -> Result<(), StorageError> {
    let statement = match items {
        CycleItems::Seasons => note_search_cycle_sql!("seasons"),
        CycleItems::Albums => note_search_cycle_sql!("albums"),
    };
    sqlx::query(statement)
        .bind(serde_json::to_string(ids)?)
        .bind(cycle.code())
        .bind(MISSED_SEARCHES_BEFORE_COUNTING)
        .execute(pool.write())
        .await?;
    Ok(())
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct StoredDetail {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    candidates: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    sample_titles: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    release_title: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    missed_sources: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    sources: Vec<String>,
}

impl TargetSearchOutcome {
    /// Why the search ended as it did.
    #[must_use]
    pub const fn reason(&self) -> SearchOutcomeReason {
        match self {
            Self::Grabbed { .. } => SearchOutcomeReason::Grabbed,
            Self::NoResults => SearchOutcomeReason::NoResults,
            Self::AllIdentityRejected { .. } => SearchOutcomeReason::AllIdentityRejected,
            Self::Unconfirmed { .. } => SearchOutcomeReason::Unconfirmed,
            Self::AllRefused { .. } => SearchOutcomeReason::AllRefused,
            Self::AllBlocklisted { .. } => SearchOutcomeReason::AllBlocklisted,
            Self::AllJudged { .. } => SearchOutcomeReason::AllJudged,
            Self::NoCapableClient { .. } => SearchOutcomeReason::NoCapableClient,
            Self::AvailabilityBlocked => SearchOutcomeReason::AvailabilityBlocked,
            Self::SourcesUnavailable { .. } => SearchOutcomeReason::SourcesUnavailable,
            Self::SearchError => SearchOutcomeReason::SearchError,
            Self::GrabError { .. } => SearchOutcomeReason::GrabError,
            Self::UnwantedMidSearch { .. } => SearchOutcomeReason::UnwantedMidSearch,
            Self::Unreached => SearchOutcomeReason::Unreached,
        }
    }

    /// Whether the search was answered and left nothing to grab: no result, or
    /// every candidate refused, unconfirmed, judged or blocklisted.
    #[must_use]
    pub const fn found_nothing(&self) -> bool {
        match self {
            Self::NoResults
            | Self::AllIdentityRejected { .. }
            | Self::Unconfirmed { .. }
            | Self::AllRefused { .. }
            | Self::AllBlocklisted { .. }
            | Self::AllJudged { .. } => true,
            Self::Grabbed { .. }
            | Self::NoCapableClient { .. }
            | Self::AvailabilityBlocked
            | Self::SourcesUnavailable { .. }
            | Self::SearchError
            | Self::GrabError { .. }
            | Self::UnwantedMidSearch { .. }
            | Self::Unreached => false,
        }
    }

    fn detail(&self) -> Option<StoredDetail> {
        match self {
            Self::NoResults | Self::AvailabilityBlocked | Self::SearchError | Self::Unreached => {
                None
            }
            Self::SourcesUnavailable { sources } => Some(StoredDetail {
                sources: sources.0.clone(),
                ..StoredDetail::default()
            }),
            Self::Unconfirmed { candidates }
            | Self::AllRefused { candidates }
            | Self::AllBlocklisted { candidates }
            | Self::AllJudged { candidates }
            | Self::NoCapableClient { candidates } => Some(StoredDetail {
                candidates: Some(*candidates),
                ..StoredDetail::default()
            }),
            Self::AllIdentityRejected {
                candidates,
                sample_titles,
            } => Some(StoredDetail {
                candidates: Some(*candidates),
                sample_titles: sample_titles
                    .iter()
                    .take(SAMPLE_TITLES)
                    .map(|title| bounded_title(title))
                    .collect(),
                ..StoredDetail::default()
            }),
            Self::Grabbed {
                candidates,
                release_title,
            }
            | Self::GrabError {
                candidates,
                release_title,
            }
            | Self::UnwantedMidSearch {
                candidates,
                release_title,
            } => Some(StoredDetail {
                candidates: Some(*candidates),
                release_title: Some(bounded_title(release_title)),
                ..StoredDetail::default()
            }),
        }
    }

    fn from_parts(reason: SearchOutcomeReason, detail: StoredDetail) -> Result<Self, StorageError> {
        let missing = || {
            StorageError::MalformedData(format!(
                "activity_event.detail: a {} outcome lacks a field it needs",
                reason.as_str()
            ))
        };
        let candidates = detail.candidates.ok_or_else(missing);
        let release_title = detail.release_title.ok_or_else(missing);
        match reason {
            SearchOutcomeReason::NoResults => Ok(Self::NoResults),
            SearchOutcomeReason::AvailabilityBlocked => Ok(Self::AvailabilityBlocked),
            SearchOutcomeReason::SourcesUnavailable => Ok(Self::SourcesUnavailable {
                sources: SourceNames::new(detail.sources),
            }),
            SearchOutcomeReason::SearchError => Ok(Self::SearchError),
            SearchOutcomeReason::Unreached => Ok(Self::Unreached),
            SearchOutcomeReason::Unconfirmed => {
                candidates.map(|candidates| Self::Unconfirmed { candidates })
            }
            SearchOutcomeReason::AllRefused => {
                candidates.map(|candidates| Self::AllRefused { candidates })
            }
            SearchOutcomeReason::AllBlocklisted => {
                candidates.map(|candidates| Self::AllBlocklisted { candidates })
            }
            SearchOutcomeReason::AllJudged => {
                candidates.map(|candidates| Self::AllJudged { candidates })
            }
            SearchOutcomeReason::NoCapableClient => {
                candidates.map(|candidates| Self::NoCapableClient { candidates })
            }
            SearchOutcomeReason::AllIdentityRejected => {
                candidates.map(|candidates| Self::AllIdentityRejected {
                    candidates,
                    sample_titles: detail.sample_titles,
                })
            }
            SearchOutcomeReason::Grabbed => candidates.and_then(|candidates| {
                release_title.map(|release_title| Self::Grabbed {
                    candidates,
                    release_title,
                })
            }),
            SearchOutcomeReason::GrabError => candidates.and_then(|candidates| {
                release_title.map(|release_title| Self::GrabError {
                    candidates,
                    release_title,
                })
            }),
            SearchOutcomeReason::UnwantedMidSearch => candidates.and_then(|candidates| {
                release_title.map(|release_title| Self::UnwantedMidSearch {
                    candidates,
                    release_title,
                })
            }),
        }
    }
}

fn bounded_title(title: &str) -> String {
    let mut kept = title.chars().filter(|&c| !hides_or_breaks_text(c));
    let head: String = kept.by_ref().take(SAMPLE_TITLE_CHARS).collect();
    if kept.next().is_some() {
        head + &TRUNCATION_MARKER.to_string()
    } else {
        head
    }
}

// Whether `c` breaks a line of text or reorders or hides the text around it: a control character, a Unicode line or paragraph separator, the combining grapheme joiner, a Hangul filler, or a format character — every character of general category Cf as of Unicode 16.
fn hides_or_breaks_text(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{ad}'
                | '\u{034f}'
                | '\u{0600}'..='\u{0605}'
                | '\u{061c}'
                | '\u{06dd}'
                | '\u{070f}'
                | '\u{0890}'..='\u{0891}'
                | '\u{08e2}'
                | '\u{115f}'
                | '\u{1160}'
                | '\u{180e}'
                | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{2064}'
                | '\u{2066}'..='\u{206f}'
                | '\u{3164}'
                | '\u{feff}'
                | '\u{ffa0}'
                | '\u{fff9}'..='\u{fffb}'
                | '\u{110bd}'
                | '\u{110cd}'
                | '\u{13430}'..='\u{1343f}'
                | '\u{1bca0}'..='\u{1bca3}'
                | '\u{1d173}'..='\u{1d17a}'
                | '\u{e0001}'..='\u{e007f}'
        )
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use crate::error::StorageError;

    use super::{
        SAMPLE_TITLE_CHARS, SearchCycle, SearchEnd, SearchOutcomeReason, SourceNames,
        TargetSearchOutcome,
    };

    // The `detail` column's CHECK bound, in characters.
    const DETAIL_CHARS: usize = 2048;

    fn round_trip_end(end: &SearchEnd) -> SearchEnd {
        let detail = end.encode_detail().expect("the detail encodes");
        SearchEnd::decode(end.outcome().reason().as_str(), detail.as_deref())
            .expect("the stored outcome decodes")
    }

    fn round_trip(outcome: &TargetSearchOutcome) -> TargetSearchOutcome {
        round_trip_end(&SearchEnd::new(outcome.clone(), SourceNames::default()))
            .outcome()
            .clone()
    }

    #[test]
    fn every_outcome_reads_back_as_it_was_stored() {
        let outcomes = vec![
            TargetSearchOutcome::Grabbed {
                candidates: 3,
                release_title: "Animals 1977 FLAC".to_owned(),
            },
            TargetSearchOutcome::NoResults,
            TargetSearchOutcome::AllIdentityRejected {
                candidates: 2,
                sample_titles: vec!["Animals Live".to_owned(), "Wish You Were Here".to_owned()],
            },
            TargetSearchOutcome::Unconfirmed { candidates: 7 },
            TargetSearchOutcome::AllRefused { candidates: 8 },
            TargetSearchOutcome::AllBlocklisted { candidates: 4 },
            TargetSearchOutcome::AllJudged { candidates: 1 },
            TargetSearchOutcome::NoCapableClient { candidates: 2 },
            TargetSearchOutcome::AvailabilityBlocked,
            TargetSearchOutcome::SourcesUnavailable {
                sources: SourceNames::new(["The Pirate Bay", "slskd"]),
            },
            TargetSearchOutcome::SearchError,
            TargetSearchOutcome::GrabError {
                candidates: 5,
                release_title: "Animals 1977 MP3".to_owned(),
            },
            TargetSearchOutcome::UnwantedMidSearch {
                candidates: 6,
                release_title: "Animals 2018 Remix".to_owned(),
            },
            TargetSearchOutcome::Unreached,
        ];

        let read_back: Vec<TargetSearchOutcome> = outcomes.iter().map(round_trip).collect();

        assert_eq!(
            outcomes, read_back,
            "every outcome survives storage unchanged"
        );
    }

    #[test]
    fn a_stored_outcome_keeps_five_clean_bounded_titles() {
        let hostile = format!("\u{202e}Evil\n\u{1b}[31m{}", "\"".repeat(400));
        let outcome = TargetSearchOutcome::AllIdentityRejected {
            candidates: 9,
            sample_titles: vec![hostile; 9],
        };

        let detail = SearchEnd::new(outcome, SourceNames::default())
            .encode_detail()
            .expect("the detail encodes")
            .expect("the outcome carries a detail");
        let read_back = SearchEnd::decode("all_identity_rejected", Some(&detail))
            .expect("the stored outcome decodes")
            .outcome()
            .clone();

        let expected_title = format!("Evil[31m{}…", "\"".repeat(SAMPLE_TITLE_CHARS - 8));
        assert_eq!(
            TargetSearchOutcome::AllIdentityRejected {
                candidates: 9,
                sample_titles: vec![expected_title; 5],
            },
            read_back,
            "five titles are kept, without control or bidi characters, cut and marked",
        );
        assert!(
            detail.chars().count() <= DETAIL_CHARS,
            "the worst-case detail fits the column's CHECK: {} characters",
            detail.chars().count(),
        );
    }

    #[test]
    fn a_stored_title_loses_its_hidden_format_characters() {
        let hidden = "\u{ad}Du\u{180e}ne\u{2060}\u{2064} \u{e0001}\u{e0041}\u{e007f}Part Two";
        let outcome = TargetSearchOutcome::Grabbed {
            candidates: 1,
            release_title: hidden.to_owned(),
        };

        assert_eq!(
            TargetSearchOutcome::Grabbed {
                candidates: 1,
                release_title: "Dune Part Two".to_owned(),
            },
            round_trip(&outcome),
            "the soft hyphen, the Mongolian vowel separator, the word joiner, the invisible operators and the tag characters are dropped",
        );
    }

    #[test]
    fn a_stored_title_loses_its_fillers_and_annotation_characters() {
        let hidden = "\u{3164}Du\u{034f}ne\u{115f}\u{1160}\u{ffa0} \u{fff9}\u{fffb}\u{1d173}\u{1d17a}Part Two";
        let outcome = TargetSearchOutcome::Grabbed {
            candidates: 1,
            release_title: hidden.to_owned(),
        };

        assert_eq!(
            TargetSearchOutcome::Grabbed {
                candidates: 1,
                release_title: "Dune Part Two".to_owned(),
            },
            round_trip(&outcome),
            "the Hangul fillers, the combining grapheme joiner, the interlinear annotation and the musical formatting characters are dropped",
        );
    }

    #[test]
    fn a_stored_title_loses_every_other_format_character() {
        let hidden = "\u{600}\u{605}Du\u{6dd}\u{70f}\u{890}\u{891}\u{8e2}ne\u{206a}\u{206f} \u{110bd}\u{110cd}\u{13430}\u{1343f}\u{1bca0}\u{1bca3}Part Two";
        let outcome = TargetSearchOutcome::Grabbed {
            candidates: 1,
            release_title: hidden.to_owned(),
        };

        assert_eq!(
            TargetSearchOutcome::Grabbed {
                candidates: 1,
                release_title: "Dune Part Two".to_owned(),
            },
            round_trip(&outcome),
            "the Arabic, Syriac, Kaithi, Egyptian hieroglyph, shorthand and deprecated format controls are dropped",
        );
    }

    #[test]
    fn a_short_title_is_kept_whole_and_unmarked() {
        let outcome = TargetSearchOutcome::Grabbed {
            candidates: 1,
            release_title: "x".repeat(SAMPLE_TITLE_CHARS),
        };

        assert_eq!(
            outcome,
            round_trip(&outcome),
            "a title at the limit is not cut"
        );
    }

    #[test]
    fn a_detail_without_a_field_its_reason_needs_is_malformed() {
        let decoded = SearchEnd::decode("grabbed", Some(r#"{"candidates":2}"#));

        assert!(
            matches!(decoded, Err(StorageError::MalformedData(_))),
            "a grabbed outcome without its release title is refused: {decoded:?}",
        );
    }

    #[test]
    fn an_unknown_reason_code_is_malformed() {
        assert!(
            matches!(
                SearchOutcomeReason::parse("teleported"),
                Err(StorageError::MalformedData(_))
            ),
            "a code no reason has is refused",
        );
    }

    #[test]
    fn only_an_answered_search_that_left_nothing_to_grab_found_nothing() {
        let found_nothing = [
            TargetSearchOutcome::NoResults,
            TargetSearchOutcome::AllIdentityRejected {
                candidates: 1,
                sample_titles: Vec::new(),
            },
            TargetSearchOutcome::Unconfirmed { candidates: 1 },
            TargetSearchOutcome::AllRefused { candidates: 1 },
            TargetSearchOutcome::AllBlocklisted { candidates: 1 },
            TargetSearchOutcome::AllJudged { candidates: 1 },
        ];
        let found_something_or_failed = [
            TargetSearchOutcome::Grabbed {
                candidates: 1,
                release_title: "Show S01".to_owned(),
            },
            TargetSearchOutcome::NoCapableClient { candidates: 1 },
            TargetSearchOutcome::AvailabilityBlocked,
            TargetSearchOutcome::SourcesUnavailable {
                sources: SourceNames::new(["The Pirate Bay"]),
            },
            TargetSearchOutcome::SearchError,
            TargetSearchOutcome::GrabError {
                candidates: 1,
                release_title: "Show S01".to_owned(),
            },
            TargetSearchOutcome::UnwantedMidSearch {
                candidates: 1,
                release_title: "Show S01".to_owned(),
            },
            TargetSearchOutcome::Unreached,
        ];
        assert_eq!(
            (vec![true; 6], vec![false; 8]),
            (
                found_nothing
                    .iter()
                    .map(TargetSearchOutcome::found_nothing)
                    .collect::<Vec<_>>(),
                found_something_or_failed
                    .iter()
                    .map(TargetSearchOutcome::found_nothing)
                    .collect::<Vec<_>>(),
            ),
            "an answered search that left nothing to grab found nothing; a grab, an error, \
             a gate, a search no source answered or an unreached search did not",
        );
    }

    #[test]
    fn only_a_search_that_found_nothing_keeps_the_sources_it_missed() {
        let missed = SourceNames::new(["The Pirate Bay"]);
        let empty = SearchEnd::new(TargetSearchOutcome::NoResults, missed.clone());
        let grabbed = SearchEnd::new(
            TargetSearchOutcome::Grabbed {
                candidates: 1,
                release_title: "Animals 1977 FLAC".to_owned(),
            },
            missed.clone(),
        );

        assert_eq!(
            (missed, SourceNames::default(), empty.clone()),
            (
                empty.missed().clone(),
                grabbed.missed().clone(),
                round_trip_end(&empty)
            ),
            "a found-nothing search keeps and stores its missed sources; a grab keeps none",
        );
    }

    #[test]
    fn a_search_weighs_on_its_items_empty_count_by_what_it_missed() {
        let missed = SourceNames::new(["The Pirate Bay"]);
        let cycles = [
            SearchEnd::new(TargetSearchOutcome::NoResults, SourceNames::default()),
            SearchEnd::new(TargetSearchOutcome::AllRefused { candidates: 2 }, missed),
            SearchEnd::new(
                TargetSearchOutcome::SourcesUnavailable {
                    sources: SourceNames::new(["The Pirate Bay"]),
                },
                SourceNames::default(),
            ),
            SearchEnd::new(TargetSearchOutcome::SearchError, SourceNames::default()),
        ]
        .map(|end| end.cycle());

        assert_eq!(
            [
                Some(SearchCycle::Empty),
                Some(SearchCycle::EmptyMissingSources),
                Some(SearchCycle::SourcesUnavailable),
                None,
            ],
            cycles,
            "an empty search counts, one that missed sources waits for a run, one no source \
             answered counts nothing, an error weighs nothing",
        );
        assert_eq!(
            (
                SearchCycle::Empty,
                SearchCycle::EmptyMissingSources,
                SearchCycle::SourcesUnavailable
            ),
            (
                SearchCycle::Empty.and(SearchCycle::Empty),
                SearchCycle::Empty.and(SearchCycle::EmptyMissingSources),
                SearchCycle::EmptyMissingSources.and(SearchCycle::SourcesUnavailable),
            ),
            "a pass is empty only when every search was, and missed sources when one did",
        );
    }

    #[test]
    fn missed_sources_are_kept_distinct_bounded_and_at_most_five() {
        let names = SourceNames::new([
            "The Pirate Bay",
            "The Pirate Bay",
            "\u{202e}slskd",
            "a",
            "b",
            "c",
            "d",
        ]);

        assert_eq!(
            vec!["The Pirate Bay", "slskd", "a", "b", "c"],
            names.names(),
            "a repeated name is kept once, a hidden character dropped, and five kept",
        );
    }
}
