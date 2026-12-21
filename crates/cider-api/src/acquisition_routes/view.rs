//! Wire DTOs for the acquisition-status read, and the pure decision that turns
//! one item's loaded facts into its verdict, gates and next search time.
//!
//! A timestamp cider computes is an RFC3339 string, as on the library views; one
//! read straight from a grab, blocklist or indexer row stays Unix seconds, as on
//! `GET /api/blocklist`. No field
//! carries a secret: grab and blocklist rows hold release labels and the reasons
//! cider recorded, and an indexer contributes only its name and last probe error.

use cider_common::rfc3339;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use cider_core::{
    BetterCopy, EpisodeAiring, LeafWant, LibraryState, Movie, MovieRelease, NextSearch,
    SearchCadence, SearchTier, SearchedItem,
};
use cider_search::{MovieAvailability, MovieSearch, SourceCauseView};
use cider_storage::{
    ActivitySubject, BlocklistEntry, ConsecutiveFailures, GrabRecord, IndexerRecord, SourceNames,
    StoredSearchOutcome, TargetSearchOutcome,
};

/// Whether cider is trying to download an item right now, in one word.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AcquisitionVerdict {
    /// The item is not monitored, so cider is not looking for it.
    NotMonitored,
    /// Every wanted file is present and no better copy is sought; nothing is
    /// left to download.
    Complete,
    /// The item is wanted and missing, or sought for a better copy, but at
    /// least one gate holds it back.
    Waiting,
    /// The item is wanted, missing and clear of every gate; cider searches for it
    /// at `next_search_at`.
    Searching,
    /// The item holds a file below its quality profile's cutoff and is clear of
    /// every gate; cider searches for a copy the profile ranks higher at
    /// `next_search_at`.
    Upgrading,
}

/// How often the automatic search tries a missing item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SearchTierView {
    /// Every re-search interval: the item has been missing for less than 30
    /// days.
    Regular,
    /// Once a day: the item has been missing for 30 days or more, or it is
    /// sought for a better copy.
    Daily,
}

impl From<SearchTier> for SearchTierView {
    fn from(tier: SearchTier) -> Self {
        match tier {
            SearchTier::Regular => Self::Regular,
            SearchTier::Daily => Self::Daily,
        }
    }
}

/// The release of a movie its search waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AwaitedReleaseView {
    /// Its cinema release.
    Cinema,
    /// Its digital release.
    Digital,
    /// Its physical (disc) release.
    Physical,
    /// Its digital and physical releases, out on the same day.
    DigitalAndPhysical,
}

impl From<MovieRelease> for AwaitedReleaseView {
    fn from(release: MovieRelease) -> Self {
        match release {
            MovieRelease::Cinema => Self::Cinema,
            MovieRelease::Digital => Self::Digital,
            MovieRelease::Physical => Self::Physical,
            MovieRelease::DigitalAndPhysical => Self::DigitalAndPhysical,
        }
    }
}

/// The release a movie's automatic search waits for while it is not out yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ReleaseGateView {
    /// The release that opens the search, its first; `null` while no release
    /// date is known.
    #[schema(required = true)]
    pub release: Option<AwaitedReleaseView>,
    /// When that release comes out (RFC3339); `null` with `release`.
    #[schema(required = true)]
    pub opens_at: Option<String>,
}

impl ReleaseGateView {
    /// The gate of `movie` at `now`, `None` once its search is open.
    #[must_use]
    pub fn of(movie: &Movie, now: Timestamp) -> Option<Self> {
        let MovieAvailability::Blocked { opens } = MovieSearch::availability(movie, now) else {
            return None;
        };
        Some(Self {
            release: opens.map(|date| date.release.into()),
            opens_at: opens.map(|date| rfc3339::print(date.at)),
        })
    }
}

/// One reason cider is not downloading an item right now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AcquisitionGate {
    /// A movie is not out yet; cider searches from its first release. An
    /// unknown release date keeps the gate shut.
    WaitingForRelease(ReleaseGateView),
    /// An episode has not aired yet.
    NotAired {
        /// When it airs (RFC3339).
        aired_at: String,
    },
    /// An episode with no air date whose season has no aired episode yet;
    /// cider searches it once one of the season's episodes has aired.
    SeasonNotAired,
    /// An album is not released yet.
    NotReleased {
        /// When it releases (RFC3339).
        released_at: String,
    },
    /// An album has no track list yet, so there is nothing to search for.
    NoTracks,
    /// Every track of an album is off its standard edition and has a file;
    /// cider searches only for standard-edition tracks.
    NoStandardTracks,
    /// The only file-less tracks of an album are off its standard edition, and
    /// cider does not search for those.
    OnlyOptionalMissing {
        /// How many optional tracks have no file.
        optional_tracks: u32,
    },
    /// A grab is downloading in the download client.
    Downloading,
    /// A grab is open but its download is not in flight: it finished and waits
    /// for the import, or it stalled and waits for the stall check to retire it.
    OpenGrab,
    /// Recent grabs failed, so the automatic search waits before trying again.
    FailureBackoff {
        /// Failures since the last successful import.
        consecutive_failures: u32,
        /// The most recent failure (RFC3339).
        last_failed_at: String,
        /// When the automatic search may try again (RFC3339).
        until: String,
    },
}

impl AcquisitionGate {
    /// The gate an episode `airing` as given waits on at `now`; `None` once it
    /// has aired.
    #[must_use]
    pub fn episode_airing(airing: EpisodeAiring, now: Timestamp) -> Option<Self> {
        if airing.has_aired(now) {
            return None;
        }
        Some(match airing {
            EpisodeAiring::Dated(aired_at) => Self::NotAired {
                aired_at: rfc3339::print(aired_at),
            },
            EpisodeAiring::Undated { .. } => Self::SeasonNotAired,
        })
    }

    /// An album that releases at `released_at`.
    #[must_use]
    pub fn not_released(released_at: Timestamp) -> Self {
        Self::NotReleased {
            released_at: rfc3339::print(released_at),
        }
    }
}

/// One grab of the item that was retired as failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct FailedGrabView {
    /// The grab's id.
    pub id: i64,
    /// The release title at grab time.
    pub release_title: String,
    /// The indexer the release came from, or `null` when none was recorded.
    #[schema(required = true)]
    pub indexer: Option<String>,
    /// When it was grabbed, Unix seconds.
    pub grabbed_at: i64,
    /// Why it was retired, or `null` for a grab retired before reasons were
    /// recorded.
    #[schema(required = true)]
    pub failure_reason: Option<String>,
}

/// One release cider will not grab again for the item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct BlocklistedReleaseView {
    /// The blocklist entry's id.
    pub id: i64,
    /// The release's blocklist key, which `DELETE /api/blocklist/{release_id}`
    /// takes.
    pub release_id: String,
    /// The release title, or `null` when none was recorded.
    #[schema(required = true)]
    pub release_title: Option<String>,
    /// Why it was blocklisted.
    pub reason: String,
    /// The indexer it came from, or `null` when none was recorded.
    #[schema(required = true)]
    pub indexer: Option<String>,
    /// When it was blocklisted, Unix seconds.
    pub blocklisted_at: i64,
}

/// What the music matcher made of a judged release's files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum JudgedOutcome {
    /// Some of its files were imported.
    Imported,
    /// None of its files matched the album, and the grab was retired.
    Rejected,
}

/// One release of an album the running music matcher already judged; the
/// automatic search skips it, since the same matcher would reach the same
/// verdict on the same files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct JudgedReleaseView {
    /// The grab's id.
    pub id: i64,
    /// The release title at grab time.
    pub release_title: String,
    /// The indexer the release came from, or `null` when none was recorded.
    #[schema(required = true)]
    pub indexer: Option<String>,
    /// When it was grabbed, Unix seconds.
    pub grabbed_at: i64,
    /// What the matcher made of its files.
    pub outcome: JudgedOutcome,
}

/// An enabled indexer the item's search skips right now because its run of
/// failures holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SkippedIndexerView {
    /// The indexer's id.
    pub id: i64,
    /// The indexer's name.
    pub name: String,
    /// Why it sits out.
    pub cause: SourceCauseView,
    /// Unix seconds: when a rate limit or a run of timeouts lets it back into
    /// the searches, or when cider checks it again.
    pub until: i64,
    /// The newest failure, in its adapter's words.
    pub detail: String,
}

/// The season an episode belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct EpisodeSeasonView {
    /// The season id.
    pub id: i64,
    /// The season number.
    pub number: u16,
    /// Whether the season is monitored.
    pub monitored: bool,
}

/// How a search of the item ended.
///
/// Release titles come from indexers and are served as recorded: at most 120
/// characters (plus `…` when cut), with no control, bidi, zero-width, filler,
/// tag or other invisible format character; render them as text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum SearchResultView {
    /// A release was picked and sent to the download client.
    Grabbed {
        /// Releases the search found.
        candidates: u32,
        /// The grabbed release.
        release_title: String,
    },
    /// The indexers returned no release.
    NoResults {
        /// The sources the search missed, at most five; omitted when none.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        missed_sources: Vec<String>,
    },
    /// Every release found was refused as not this item.
    AllIdentityRejected {
        /// Releases the search found.
        candidates: u32,
        /// Up to five of the refused titles.
        sample_titles: Vec<String>,
        /// The sources the search missed, at most five; omitted when none.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        missed_sources: Vec<String>,
    },
    /// Releases were named for this item, but none could be confirmed to be
    /// it: their file lists did not hold it or could not be read.
    Unconfirmed {
        /// Releases the search found.
        candidates: u32,
        /// The sources the search missed, at most five; omitted when none.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        missed_sources: Vec<String>,
    },
    /// Releases were found, but every one was refused for its quality, its
    /// language or its files.
    AllRefused {
        /// Releases the search found.
        candidates: u32,
        /// The sources the search missed, at most five; omitted when none.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        missed_sources: Vec<String>,
    },
    /// Every release accepted as this item is blocklisted.
    AllBlocklisted {
        /// Releases the search found.
        candidates: u32,
        /// The sources the search missed, at most five; omitted when none.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        missed_sources: Vec<String>,
    },
    /// Every acceptable release was already tried for this item.
    AllJudged {
        /// Releases the search found.
        candidates: u32,
        /// The sources the search missed, at most five; omitted when none.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        missed_sources: Vec<String>,
    },
    /// Every acceptable release is sent over a transport no usable download
    /// client takes (a Usenet release with no Usenet client, a Soulseek folder
    /// with no Soulseek client, a magnet whose only torrent client is
    /// egress-blocked).
    NoCapableClient {
        /// Releases the search found.
        candidates: u32,
    },
    /// The movie's release gate held it; no indexer was asked.
    AvailabilityBlocked,
    /// Every source the search would have asked sat out until a wait passes,
    /// so none was asked.
    SourcesUnavailable {
        /// The sources that sat out, at most five.
        sources: Vec<String>,
    },
    /// The search failed.
    SearchError,
    /// A release was picked, but sending it to the download client failed.
    GrabError {
        /// Releases the search found.
        candidates: u32,
        /// The release that could not be grabbed.
        release_title: String,
    },
    /// A release was picked, but the item stopped being wanted during the
    /// search, so it was not grabbed.
    UnwantedMidSearch {
        /// Releases the search found.
        candidates: u32,
        /// The release left ungrabbed.
        release_title: String,
    },
    /// A manual search-missing run ran out of time before reaching the item.
    Unreached,
}

/// How the last automatic or manual search of the item ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct LastSearchOutcomeView {
    /// When a search first ended this way (RFC3339). A search that ends the
    /// way the last one did records nothing, so later searches may have ended
    /// the same way since; `result`'s counts are this first search's.
    pub since: String,
    /// Whether this is the outcome of the episode's season-pack search, which
    /// is newer than the episode's own. Always `false` for a movie or an album.
    pub season_pack: bool,
    /// How the search ended.
    pub result: SearchResultView,
}

/// Why a movie, episode or album is or is not downloading, computed from the
/// library, grab, blocklist and indexer rows when it is read, plus how its last
/// search ended, the one stored fact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AcquisitionStatusView {
    /// The overall answer.
    pub verdict: AcquisitionVerdict,
    /// Every gate holding the item back, or the optional-tracks note on a
    /// complete album; empty when nothing holds it.
    pub gates: Vec<AcquisitionGate>,
    /// When the automatic search last searched the item (RFC3339). `null` when
    /// it never did, and unless the item is wanted and missing, or sought for
    /// a better copy, and held by nothing but the failure backoff: the loop
    /// stamps a movie not out yet without asking any indexer, so that stamp is
    /// not shown.
    #[schema(required = true)]
    pub last_search_at: Option<String>,
    /// When the automatic search next tries the item (RFC3339): the latest of
    /// its next search on its tier, the next visit of its movie, series or
    /// artist after the re-search interval, and the failure backoff's end, or
    /// now when none applies. Only the backoff applies while the item is owed a
    /// search at once, after a dead Usenet post. `null` unless the item is
    /// wanted and missing, or sought for a better copy, and held by nothing
    /// but the failure backoff.
    #[schema(required = true)]
    pub next_search_at: Option<String>,
    /// How often the automatic search tries the item; `null` when
    /// `next_search_at` is.
    #[schema(required = true)]
    pub search_tier: Option<SearchTierView>,
    /// The item's most recent failed grabs, newest first; at most five.
    pub recent_failures: Vec<FailedGrabView>,
    /// How many failed grabs the item has in all.
    pub failures_total: u32,
    /// The releases cider will not grab again for the item, newest first; at
    /// most ten.
    pub blocklisted: Vec<BlocklistedReleaseView>,
    /// How many releases are blocklisted for the item in all.
    pub blocklisted_total: u32,
    /// The album releases the running music matcher already judged, newest
    /// first; at most ten. Always empty for a movie or an episode.
    pub judged: Vec<JudgedReleaseView>,
    /// How many releases of the album the running matcher judged in all.
    pub judged_total: u32,
    /// Enabled indexers the search skips right now, each with its run.
    pub skipped_sources: Vec<SkippedIndexerView>,
    /// The episode's season; `null` for a movie or an album.
    #[schema(required = true)]
    pub season: Option<EpisodeSeasonView>,
    /// How the item's last search ended; for an episode the newer of its own
    /// and its season pack's. `null` when no search has been recorded.
    #[schema(required = true)]
    pub last_outcome: Option<LastSearchOutcomeView>,
}

/// The loaded facts that decide one item's verdict, gates and schedule.
#[derive(Debug, Clone)]
pub struct AcquisitionFacts {
    /// Whether the item itself is monitored.
    pub monitored: bool,
    /// The item's state from its cider-core leaf function, fed the open-grab
    /// fact as `is_downloading` — the same predicate the acquisition loop gates
    /// on, so `Missing` is exactly "the loop wants it".
    pub state: LibraryState,
    /// The gates holding the item's search before any grab: an `Upcoming`
    /// state's, an album's track-list gates and a held item's release gate.
    pub upcoming: Vec<AcquisitionGate>,
    /// Whether a grab of the item is open.
    pub open_grab: bool,
    /// Whether the item's open grab is downloading in the client; never
    /// without `open_grab`.
    pub in_flight: bool,
    /// The copy better than its held files the item's profile takes, whatever
    /// grab is open; `None` when it holds no file or its profile takes none.
    pub better_copy: Option<BetterCopy>,
    /// File-less tracks off the standard edition (albums only; zero otherwise).
    pub optional_missing: u32,
    /// The item's failures since its last import.
    pub failures: ConsecutiveFailures,
    /// The item as the re-search cadence reads it.
    pub searched: SearchedItem,
    /// When the automatic search last visited the item's movie, series or
    /// artist.
    pub scope_last_search_at: Option<Timestamp>,
    /// The loops' re-search cadence.
    pub cadence: SearchCadence,
}

/// The item's grab, blocklist and indexer rows, as the view lists them.
#[derive(Debug, Clone, Default)]
pub struct AcquisitionRecords {
    /// The item's most recent failed grabs, newest first.
    pub recent_failures: Vec<FailedGrabView>,
    /// How many failed grabs the item has in all.
    pub failures_total: u32,
    /// The item's blocklisted releases, newest first.
    pub blocklisted: Vec<BlocklistedReleaseView>,
    /// How many releases are blocklisted for the item in all.
    pub blocklisted_total: u32,
    /// The album releases the running matcher judged, newest first.
    pub judged: Vec<JudgedReleaseView>,
    /// How many releases of the album the running matcher judged in all.
    pub judged_total: u32,
    /// Enabled indexers the search skips, each with its run.
    pub skipped_sources: Vec<SkippedIndexerView>,
    /// How the item's last search ended, if one was recorded.
    pub last_outcome: Option<LastSearchOutcomeView>,
}

impl AcquisitionStatusView {
    /// Decide the view for `facts` as of `now`, carrying `records` and `season`
    /// through unchanged.
    #[must_use]
    pub fn assemble(
        facts: &AcquisitionFacts,
        records: AcquisitionRecords,
        season: Option<EpisodeSeasonView>,
        now: Timestamp,
    ) -> Self {
        debug_assert!(facts.open_grab || !facts.in_flight);
        let held = if facts.monitored {
            state_gates(facts)
        } else {
            Vec::new()
        };
        let backoff = facts
            .backs_off()
            .then(|| backoff_gate(facts.failures, now))
            .flatten();
        let schedule = facts.next_search(now);
        let verdict = verdict(facts, !held.is_empty(), backoff.is_some());
        debug_assert_eq!(
            verdict == AcquisitionVerdict::Upgrading,
            facts.upgrading(now)
        );
        Self {
            verdict,
            gates: held.into_iter().chain(backoff).collect(),
            last_search_at: schedule
                .and(facts.searched.last_search_at)
                .map(rfc3339::print),
            next_search_at: schedule.map(|next| rfc3339::print(next.at)),
            search_tier: schedule.map(|next| next.tier.into()),
            recent_failures: records.recent_failures,
            failures_total: records.failures_total,
            blocklisted: records.blocklisted,
            blocklisted_total: records.blocklisted_total,
            judged: records.judged,
            judged_total: records.judged_total,
            skipped_sources: records.skipped_sources,
            season,
            last_outcome: records.last_outcome,
        }
    }
}

impl AcquisitionFacts {
    /// When the automatic search next tries the item, and on which tier; `None`
    /// unless it is monitored and missing, or sought for a better copy with no
    /// grab open.
    pub(crate) fn next_search(&self, now: Timestamp) -> Option<NextSearch> {
        self.searched_now().then(|| schedule(self, now))
    }

    /// Whether the automatic search seeks a copy better than the file the
    /// monitored item holds, also while a grab of one is open; never while a
    /// release or air gate holds the item.
    pub(crate) fn seeks_better_copy(&self) -> bool {
        self.better_copy_wanted() && self.upcoming.is_empty()
    }

    /// Whether the read answers `upgrading` as of `now`: the automatic search
    /// takes up the search for a better copy when its turn comes, no gate,
    /// open grab or failure backoff holding it.
    pub(crate) fn upgrading(&self, now: Timestamp) -> bool {
        self.seeks_better_copy() && !self.open_grab && backoff_gate(self.failures, now).is_none()
    }

    fn want(&self) -> Option<LeafWant> {
        cider_core::leaf_want(self.state, self.better_copy.clone())
    }

    // Whatever gate or grab holds the search of it.
    fn better_copy_wanted(&self) -> bool {
        self.monitored && matches!(self.want(), Some(LeafWant::BetterCopy(_)))
    }

    fn searched_now(&self) -> bool {
        self.monitored
            && match self.want() {
                Some(LeafWant::File) => true,
                Some(LeafWant::BetterCopy(_)) => !self.open_grab && self.upcoming.is_empty(),
                None => false,
            }
    }

    fn backs_off(&self) -> bool {
        self.monitored
            && match self.want() {
                Some(LeafWant::File) => true,
                Some(LeafWant::BetterCopy(_)) => !self.open_grab,
                None => matches!(self.state, LibraryState::Upcoming),
            }
    }
}

fn state_gates(facts: &AcquisitionFacts) -> Vec<AcquisitionGate> {
    match facts.state {
        LibraryState::Available if facts.better_copy_wanted() => facts
            .upcoming
            .iter()
            .cloned()
            .chain(facts.open_grab.then(|| grab_gate(facts.in_flight)))
            .collect(),
        LibraryState::Available => (0 < facts.optional_missing)
            .then_some(AcquisitionGate::OnlyOptionalMissing {
                optional_tracks: facts.optional_missing,
            })
            .into_iter()
            .collect(),
        LibraryState::Downloading => vec![grab_gate(facts.in_flight)],
        LibraryState::Upcoming => facts.upcoming.clone(),
        LibraryState::Missing => Vec::new(),
    }
}

const fn grab_gate(in_flight: bool) -> AcquisitionGate {
    if in_flight {
        AcquisitionGate::Downloading
    } else {
        AcquisitionGate::OpenGrab
    }
}

fn backoff_gate(backoff: ConsecutiveFailures, now: Timestamp) -> Option<AcquisitionGate> {
    backoff
        .failure()
        .zip(backoff.backoff_until())
        .filter(|(_streak, until)| now < *until)
        .map(
            |((consecutive_failures, last_failed_at), until)| AcquisitionGate::FailureBackoff {
                consecutive_failures,
                last_failed_at: rfc3339::print(last_failed_at),
                until: rfc3339::print(until),
            },
        )
}

fn schedule(facts: &AcquisitionFacts, now: Timestamp) -> NextSearch {
    let item = facts.cadence.next_search(facts.searched, now);
    let visit = facts
        .scope_last_search_at
        .filter(|_last| !facts.searched.owes_retry)
        .map(|last| {
            last.checked_add(facts.cadence.base())
                .unwrap_or(Timestamp::MAX)
        });
    NextSearch {
        at: visit
            .into_iter()
            .chain(facts.failures.backoff_until())
            .fold(item.at, Timestamp::max),
        tier: item.tier,
    }
}

fn verdict(facts: &AcquisitionFacts, held: bool, backed_off: bool) -> AcquisitionVerdict {
    if !facts.monitored {
        AcquisitionVerdict::NotMonitored
    } else if matches!(facts.state, LibraryState::Available) && !facts.better_copy_wanted() {
        AcquisitionVerdict::Complete
    } else if held || backed_off {
        AcquisitionVerdict::Waiting
    } else if facts.seeks_better_copy() {
        AcquisitionVerdict::Upgrading
    } else {
        AcquisitionVerdict::Searching
    }
}

impl From<GrabRecord> for FailedGrabView {
    fn from(grab: GrabRecord) -> Self {
        Self {
            id: grab.id,
            release_title: grab.title,
            indexer: grab.indexer,
            grabbed_at: grab.grabbed_at,
            failure_reason: grab.failure_reason,
        }
    }
}

impl From<BlocklistEntry> for BlocklistedReleaseView {
    fn from(entry: BlocklistEntry) -> Self {
        Self {
            id: entry.id,
            release_id: entry.release_id,
            release_title: entry.title,
            reason: entry.reason,
            indexer: entry.indexer,
            blocklisted_at: entry.blocklisted_at,
        }
    }
}

impl From<GrabRecord> for JudgedReleaseView {
    /// A judged grab is terminal: retired as failed when the matcher rejected
    /// every file, imported otherwise.
    fn from(grab: GrabRecord) -> Self {
        let outcome = if grab.is_failed() {
            JudgedOutcome::Rejected
        } else {
            JudgedOutcome::Imported
        };
        Self {
            id: grab.id,
            release_title: grab.title,
            indexer: grab.indexer,
            grabbed_at: grab.grabbed_at,
            outcome,
        }
    }
}

impl From<StoredSearchOutcome> for LastSearchOutcomeView {
    fn from(stored: StoredSearchOutcome) -> Self {
        Self {
            since: rfc3339::print(stored.at),
            season_pack: matches!(stored.subject, ActivitySubject::Season(_)),
            result: SearchResultView::of(stored.outcome, &stored.missed),
        }
    }
}

impl SearchResultView {
    /// The view of a search that ended in `outcome` and, when it found
    /// nothing, `missed` these sources.
    #[must_use]
    pub fn of(outcome: TargetSearchOutcome, missed: &SourceNames) -> Self {
        let missed_sources = missed.names().to_vec();
        match outcome {
            TargetSearchOutcome::Grabbed {
                candidates,
                release_title,
            } => Self::Grabbed {
                candidates,
                release_title,
            },
            TargetSearchOutcome::NoResults => Self::NoResults { missed_sources },
            TargetSearchOutcome::AllIdentityRejected {
                candidates,
                sample_titles,
            } => Self::AllIdentityRejected {
                candidates,
                sample_titles,
                missed_sources,
            },
            TargetSearchOutcome::Unconfirmed { candidates } => Self::Unconfirmed {
                candidates,
                missed_sources,
            },
            TargetSearchOutcome::AllRefused { candidates } => Self::AllRefused {
                candidates,
                missed_sources,
            },
            TargetSearchOutcome::AllBlocklisted { candidates } => Self::AllBlocklisted {
                candidates,
                missed_sources,
            },
            TargetSearchOutcome::AllJudged { candidates } => Self::AllJudged {
                candidates,
                missed_sources,
            },
            TargetSearchOutcome::NoCapableClient { candidates } => {
                Self::NoCapableClient { candidates }
            }
            TargetSearchOutcome::AvailabilityBlocked => Self::AvailabilityBlocked,
            TargetSearchOutcome::SourcesUnavailable { sources } => Self::SourcesUnavailable {
                sources: sources.names().to_vec(),
            },
            TargetSearchOutcome::SearchError => Self::SearchError,
            TargetSearchOutcome::GrabError {
                candidates,
                release_title,
            } => Self::GrabError {
                candidates,
                release_title,
            },
            TargetSearchOutcome::UnwantedMidSearch {
                candidates,
                release_title,
            } => Self::UnwantedMidSearch {
                candidates,
                release_title,
            },
            TargetSearchOutcome::Unreached => Self::Unreached,
        }
    }
}

impl SkippedIndexerView {
    /// The view of `indexer` while its run holds at `now` (Unix seconds);
    /// `None` when it has no run or its run lapsed.
    #[must_use]
    pub fn at(indexer: IndexerRecord, now: i64) -> Option<Self> {
        let run = indexer.sit_out.filter(|run| run.holds(now))?;
        Some(Self {
            id: indexer.id,
            name: indexer.name,
            cause: run.cause().into(),
            until: run.until(),
            detail: run.detail().as_str().to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use cider_common::rfc3339;

    use cider_core::{LibraryState, MediaType, QualityTier, SearchCadence, SearchedItem, Sought};
    use cider_storage::ConsecutiveFailures;
    use cider_storage::test_util::{self, at};
    use jiff::{SignedDuration, Timestamp};

    use super::{
        AcquisitionFacts, AcquisitionGate, AcquisitionRecords, AcquisitionStatusView,
        AcquisitionVerdict, ReleaseGateView, SearchTierView,
    };

    const HOUR: i64 = 3_600;

    fn rfc(secs: i64) -> String {
        rfc3339::print(at(secs))
    }

    // A monitored, file-less item the loop wants, searched at hour 10 with a four-hour re-search interval and no failures.
    fn wanted() -> AcquisitionFacts {
        AcquisitionFacts {
            monitored: true,
            state: LibraryState::Missing,
            upcoming: Vec::new(),
            open_grab: false,
            in_flight: false,
            better_copy: None,
            optional_missing: 0,
            failures: ConsecutiveFailures::none(),
            searched: SearchedItem {
                last_search_at: Some(at(10 * HOUR)),
                sought: Sought::Missing { since: at(0) },
                owes_retry: false,
            },
            scope_last_search_at: Some(at(10 * HOUR)),
            cadence: SearchCadence::new(SignedDuration::from_hours(4)),
        }
    }

    fn assemble(facts: &AcquisitionFacts, now: Timestamp) -> AcquisitionStatusView {
        AcquisitionStatusView::assemble(facts, AcquisitionRecords::default(), None, now)
    }

    fn status(
        verdict: AcquisitionVerdict,
        gates: Vec<AcquisitionGate>,
        last_search_at: Option<String>,
        next_search_at: Option<String>,
    ) -> AcquisitionStatusView {
        AcquisitionStatusView {
            verdict,
            gates,
            search_tier: next_search_at.as_ref().map(|_next| SearchTierView::Regular),
            last_search_at,
            next_search_at,
            recent_failures: Vec::new(),
            failures_total: 0,
            blocklisted: Vec::new(),
            blocklisted_total: 0,
            judged: Vec::new(),
            judged_total: 0,
            skipped_sources: Vec::new(),
            season: None,
            last_outcome: None,
        }
    }

    #[test]
    fn a_wanted_item_is_searched_at_its_scopes_next_recheck() {
        assert_eq!(
            status(
                AcquisitionVerdict::Searching,
                Vec::new(),
                Some(rfc(10 * HOUR)),
                Some(rfc(14 * HOUR)),
            ),
            assemble(&wanted(), at(11 * HOUR)),
        );
    }

    #[test]
    fn an_item_missing_for_thirty_days_is_tried_a_day_after_its_last_search() {
        let day = 24 * HOUR;
        let facts = AcquisitionFacts {
            searched: SearchedItem {
                last_search_at: Some(at(40 * day)),
                sought: Sought::Missing { since: at(0) },
                owes_retry: false,
            },
            scope_last_search_at: Some(at(40 * day + HOUR)),
            ..wanted()
        };
        let mut expected = status(
            AcquisitionVerdict::Searching,
            Vec::new(),
            Some(rfc(40 * day)),
            Some(rfc(41 * day)),
        );
        expected.search_tier = Some(SearchTierView::Daily);
        assert_eq!(
            expected,
            assemble(&facts, at(40 * day + 2 * HOUR)),
            "its own last search decides, a day on, not its scope's next visit",
        );
    }

    #[test]
    fn an_item_owed_a_retry_is_tried_now_unless_it_backs_off() {
        let owed = AcquisitionFacts {
            searched: SearchedItem {
                owes_retry: true,
                ..wanted().searched
            },
            ..wanted()
        };
        let backed_off = AcquisitionFacts {
            failures: ConsecutiveFailures::since(1, at(11 * HOUR)),
            ..owed.clone()
        };
        assert_eq!(
            [11 * HOUR, 15 * HOUR].map(|next| Some(rfc(next))),
            [owed, backed_off].map(|facts| assemble(&facts, at(11 * HOUR)).next_search_at),
        );
    }

    #[test]
    fn a_scope_visit_past_the_last_instant_puts_the_next_search_there() {
        let facts = AcquisitionFacts {
            searched: SearchedItem {
                last_search_at: None,
                sought: Sought::Missing { since: at(0) },
                owes_retry: false,
            },
            cadence: SearchCadence::new(SignedDuration::from_secs(i64::MAX)),
            ..wanted()
        };
        assert_eq!(
            status(
                AcquisitionVerdict::Searching,
                Vec::new(),
                None,
                Some(rfc3339::print(Timestamp::MAX)),
            ),
            assemble(&facts, at(11 * HOUR)),
        );
    }

    #[test]
    fn an_item_never_searched_waits_for_its_scopes_next_visit() {
        let facts = AcquisitionFacts {
            searched: SearchedItem {
                last_search_at: None,
                sought: Sought::Missing { since: at(0) },
                owes_retry: false,
            },
            ..wanted()
        };
        assert_eq!(
            status(
                AcquisitionVerdict::Searching,
                Vec::new(),
                None,
                Some(rfc(14 * HOUR)),
            ),
            assemble(&facts, at(11 * HOUR)),
        );
    }

    #[test]
    fn a_never_searched_wanted_item_is_due_now() {
        let facts = AcquisitionFacts {
            searched: SearchedItem {
                last_search_at: None,
                sought: Sought::Missing { since: at(0) },
                owes_retry: false,
            },
            scope_last_search_at: None,
            ..wanted()
        };
        assert_eq!(
            status(
                AcquisitionVerdict::Searching,
                Vec::new(),
                None,
                Some(rfc(11 * HOUR))
            ),
            assemble(&facts, at(11 * HOUR)),
        );
    }

    #[test]
    fn the_status_prints_its_instants_as_rfc3339_with_a_utc_offset() {
        let facts = AcquisitionFacts {
            failures: ConsecutiveFailures::since(2, at(12 * HOUR)),
            ..wanted()
        };
        assert_eq!(
            status(
                AcquisitionVerdict::Waiting,
                vec![AcquisitionGate::FailureBackoff {
                    consecutive_failures: 2,
                    last_failed_at: "1970-01-01T12:00:00+00:00".to_owned(),
                    until: "1970-01-01T20:00:00+00:00".to_owned(),
                }],
                Some("1970-01-01T10:00:00+00:00".to_owned()),
                Some("1970-01-01T20:00:00+00:00".to_owned()),
            ),
            assemble(&facts, at(13 * HOUR)),
        );
    }

    #[test]
    fn a_cleared_backoff_is_no_gate_and_the_recheck_decides() {
        let facts = AcquisitionFacts {
            failures: ConsecutiveFailures::since(1, at(HOUR)),
            ..wanted()
        };
        assert_eq!(
            status(
                AcquisitionVerdict::Searching,
                Vec::new(),
                Some(rfc(10 * HOUR)),
                Some(rfc(14 * HOUR)),
            ),
            assemble(&facts, at(11 * HOUR)),
        );
    }

    #[test]
    fn a_release_gate_shows_instead_of_the_last_search() {
        // An availability-blocked movie still has its scope stamped by the loop,
        // but no indexer was asked: the view names the gate and no schedule.
        let facts = AcquisitionFacts {
            state: LibraryState::Upcoming,
            upcoming: vec![AcquisitionGate::WaitingForRelease(ReleaseGateView {
                release: None,
                opens_at: None,
            })],
            ..wanted()
        };
        assert_eq!(
            status(
                AcquisitionVerdict::Waiting,
                vec![AcquisitionGate::WaitingForRelease(ReleaseGateView {
                    release: None,
                    opens_at: None,
                })],
                None,
                None,
            ),
            assemble(&facts, at(11 * HOUR)),
        );
    }

    #[test]
    fn an_upcoming_item_in_backoff_lists_both_gates() {
        let not_aired = AcquisitionGate::NotAired {
            aired_at: rfc3339::print(at(30 * HOUR)),
        };
        let facts = AcquisitionFacts {
            state: LibraryState::Upcoming,
            upcoming: vec![not_aired.clone()],
            failures: ConsecutiveFailures::since(1, at(10 * HOUR)),
            ..wanted()
        };
        let view = assemble(&facts, at(11 * HOUR));
        assert_eq!(AcquisitionVerdict::Waiting, view.verdict);
        assert_eq!(
            vec![
                not_aired,
                AcquisitionGate::FailureBackoff {
                    consecutive_failures: 1,
                    last_failed_at: rfc3339::print(at(10 * HOUR)),
                    until: rfc3339::print(at(14 * HOUR)),
                },
            ],
            view.gates,
        );
    }

    #[test]
    fn an_open_grab_in_flight_reads_downloading() {
        let facts = AcquisitionFacts {
            state: LibraryState::Downloading,
            open_grab: true,
            in_flight: true,
            ..wanted()
        };
        assert_eq!(
            status(
                AcquisitionVerdict::Waiting,
                vec![AcquisitionGate::Downloading],
                None,
                None,
            ),
            assemble(&facts, at(11 * HOUR)),
        );
    }

    #[test]
    fn an_open_grab_not_in_flight_reads_open_grab() {
        let facts = AcquisitionFacts {
            state: LibraryState::Downloading,
            open_grab: true,
            in_flight: false,
            failures: ConsecutiveFailures::since(1, at(10 * HOUR)),
            ..wanted()
        };
        assert_eq!(
            status(
                AcquisitionVerdict::Waiting,
                vec![AcquisitionGate::OpenGrab],
                None,
                None,
            ),
            assemble(&facts, at(11 * HOUR)),
            "an open grab is the gate; an older failure streak does not add one",
        );
    }

    #[test]
    fn a_complete_album_missing_only_optional_tracks_notes_them() {
        let facts = AcquisitionFacts {
            state: LibraryState::Available,
            optional_missing: 2,
            ..wanted()
        };
        assert_eq!(
            status(
                AcquisitionVerdict::Complete,
                vec![AcquisitionGate::OnlyOptionalMissing { optional_tracks: 2 }],
                None,
                None,
            ),
            assemble(&facts, at(11 * HOUR)),
        );
    }

    #[test]
    fn a_complete_item_has_no_gate() {
        let facts = AcquisitionFacts {
            state: LibraryState::Available,
            ..wanted()
        };
        assert_eq!(
            status(AcquisitionVerdict::Complete, Vec::new(), None, None),
            assemble(&facts, at(11 * HOUR)),
        );
    }

    // A monitored item holding a Blu-ray 1080p file under a profile that upgrades to 4K, sought for a better copy and last searched at hour 10.
    fn upgrading() -> AcquisitionFacts {
        let profile = test_util::quality_profile(
            "4K",
            MediaType::Movies,
            &[QualityTier::WebDl2160p, QualityTier::BluRay1080p],
            QualityTier::WebDl2160p,
        );
        AcquisitionFacts {
            state: LibraryState::Available,
            better_copy: profile.better_copy(QualityTier::BluRay1080p).ok(),
            searched: SearchedItem {
                last_search_at: Some(at(10 * HOUR)),
                sought: Sought::BetterCopy,
                owes_retry: false,
            },
            ..wanted()
        }
    }

    #[test]
    fn an_item_sought_for_a_better_copy_is_upgrading_once_a_day() {
        let mut expected = status(
            AcquisitionVerdict::Upgrading,
            Vec::new(),
            Some(rfc(10 * HOUR)),
            Some(rfc(34 * HOUR)),
        );
        expected.search_tier = Some(SearchTierView::Daily);
        assert_eq!(
            (expected, true),
            (
                assemble(&upgrading(), at(11 * HOUR)),
                upgrading().seeks_better_copy()
            ),
        );
    }

    #[test]
    fn an_item_whose_better_copy_downloads_waits_on_its_grab() {
        let downloading = AcquisitionFacts {
            open_grab: true,
            in_flight: true,
            ..upgrading()
        };
        let finished = AcquisitionFacts {
            in_flight: false,
            ..downloading.clone()
        };
        assert_eq!(
            [
                (
                    status(
                        AcquisitionVerdict::Waiting,
                        vec![AcquisitionGate::Downloading],
                        None,
                        None
                    ),
                    true
                ),
                (
                    status(
                        AcquisitionVerdict::Waiting,
                        vec![AcquisitionGate::OpenGrab],
                        None,
                        None
                    ),
                    true
                ),
            ],
            [downloading, finished]
                .map(|facts| (assemble(&facts, at(11 * HOUR)), facts.seeks_better_copy())),
            "the search waits on the grab and still seeks the better copy",
        );
    }

    #[test]
    fn an_upgrading_item_in_backoff_waits_for_it() {
        let facts = AcquisitionFacts {
            failures: ConsecutiveFailures::since(1, at(12 * HOUR)),
            ..upgrading()
        };
        let mut expected = status(
            AcquisitionVerdict::Waiting,
            vec![AcquisitionGate::FailureBackoff {
                consecutive_failures: 1,
                last_failed_at: rfc(12 * HOUR),
                until: rfc(16 * HOUR),
            }],
            Some(rfc(10 * HOUR)),
            Some(rfc(34 * HOUR)),
        );
        expected.search_tier = Some(SearchTierView::Daily);
        assert_eq!(expected, assemble(&facts, at(13 * HOUR)));
    }

    #[test]
    fn a_held_item_its_release_gate_holds_waits_on_it_and_seeks_nothing() {
        let gate = AcquisitionGate::WaitingForRelease(ReleaseGateView {
            release: None,
            opens_at: None,
        });
        let facts = AcquisitionFacts {
            upcoming: vec![gate.clone()],
            failures: ConsecutiveFailures::since(1, at(10 * HOUR)),
            ..upgrading()
        };
        assert_eq!(
            (
                status(
                    AcquisitionVerdict::Waiting,
                    vec![
                        gate,
                        AcquisitionGate::FailureBackoff {
                            consecutive_failures: 1,
                            last_failed_at: rfc(10 * HOUR),
                            until: rfc(14 * HOUR),
                        },
                    ],
                    None,
                    None,
                ),
                false,
            ),
            (assemble(&facts, at(11 * HOUR)), facts.seeks_better_copy()),
        );
    }

    #[test]
    fn an_item_its_profile_takes_no_better_copy_of_is_complete() {
        let facts = AcquisitionFacts {
            better_copy: None,
            open_grab: true,
            in_flight: true,
            ..upgrading()
        };
        assert_eq!(
            (
                status(AcquisitionVerdict::Complete, Vec::new(), None, None),
                false
            ),
            (assemble(&facts, at(11 * HOUR)), facts.seeks_better_copy()),
            "a grab of a copy the search does not seek holds nothing back",
        );
    }

    #[test]
    fn an_unmonitored_item_seeks_no_better_copy() {
        let facts = AcquisitionFacts {
            monitored: false,
            ..upgrading()
        };
        assert_eq!(
            (
                status(AcquisitionVerdict::NotMonitored, Vec::new(), None, None),
                false
            ),
            (assemble(&facts, at(11 * HOUR)), facts.seeks_better_copy()),
        );
    }

    #[test]
    fn an_unmonitored_item_is_not_wanted_whatever_its_state() {
        let facts = AcquisitionFacts {
            monitored: false,
            failures: ConsecutiveFailures::since(1, at(10 * HOUR)),
            ..wanted()
        };
        assert_eq!(
            status(AcquisitionVerdict::NotMonitored, Vec::new(), None, None),
            assemble(&facts, at(11 * HOUR)),
        );
    }
}
