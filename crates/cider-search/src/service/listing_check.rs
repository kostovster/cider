//! Reads candidates' file lists and keeps those that hold the wanted album or
//! track.

use std::collections::hash_map::Entry;
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use cider_common::settings_validation::EgressPolicy;
use cider_download::nzb::Nzb;
use cider_download::{FileSelection, ReleaseUrl};
use cider_storage::{IndexerRecord, Storage};
use jiff::Timestamp;
use tokio::task::{JoinError, JoinSet};

use crate::album_match::{self, ExpectedAlbum};
use crate::error::SearchServiceError;
use crate::release_fetch::{self, ResolvedGrabbable, Served};
use crate::torrent_meta::{self, FileListing};

use super::SearchService;
use super::release_view::ReleaseView;

// Each survivor cost a `.torrent` fetch, so the bound stops a large-discography artist from turning one fallback into dozens of credential-bearing fetches; the candidates are score-ordered, so the best packs are inspected first.
const MAX_PACK_CANDIDATES: usize = 20;

// Enough that one slow tracker does not serialise the pass behind it, few enough not to burst credential-bearing fetches at a tracker.
const VERIFY_CONCURRENCY: usize = 4;

/// Who a verification pass answers, deciding how far it checks and what
/// becomes of a candidate whose file list it could not read.
///
/// Either way each tracker's adapter is built once per pass, so its fetches
/// share one session and one rate limit and run one at a time, and a fetch
/// still running when the deadline elapses is abandoned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerifyFor {
    /// An automatic grab, which takes the top candidate only: candidates are
    /// checked one at a time in rank order up to the first one kept that its
    /// indexer does not report unseeded. One whose file list cannot be read is
    /// dropped. A blocklisted one is not fetched: an album-scoped one keeps
    /// its place, a pack is dropped.
    Grab,
    /// The operator's picker, which offers every candidate: all are checked,
    /// up to `VERIFY_CONCURRENCY` trackers at once. An album-scoped release
    /// whose file list could not be read is still offered, since the operator
    /// chooses; one whose files show it is not the album is dropped, and so is
    /// one whose `.torrent` or `.nzb` URL the egress policy refuses, which no
    /// grab could fetch. A pack is offered only once proven.
    Picker,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Fit {
    // A magnet has no file list to find the folder in, so it is never one.
    Pack,
    // A magnet has no file list to check, so its name stands.
    Album,
    // A magnet has no file list to find the track's file in, so it is never one.
    Track,
}

struct PendingListing {
    rank: usize,
    release: ReleaseView,
    link: ListedLink,
}

enum ListedLink {
    Torrent(url::Url),
    Nzb(url::Url),
}

impl ListedLink {
    fn of(release: &ReleaseView) -> Option<Self> {
        match release.release_url() {
            Ok(ReleaseUrl::TorrentFile { url, .. }) => Some(Self::Torrent(url)),
            Ok(ReleaseUrl::NzbFile { url, .. }) => Some(Self::Nzb(url)),
            Ok(ReleaseUrl::Magnet(_) | ReleaseUrl::PeerFolder { .. }) | Err(_) => None,
        }
    }

    const fn url(&self) -> &url::Url {
        match self {
            Self::Torrent(url) | Self::Nzb(url) => url,
        }
    }
}

struct ListingVerdict {
    rank: usize,
    checked: Checked,
    nzb: Option<NzbCheck>,
}

struct NzbCheck {
    origin: String,
    // Whether the NZB was requested from its indexer, spending one of its downloads.
    dialled: bool,
}

enum Checked {
    // The candidate fits the album: its files do, and it is planned as a pack when it is one, or, under the album fit, it serves a magnet.
    Fits(ReleaseView),
    // The candidate does not fit: its files were read and are not the album, or, under the pack fit, it serves a magnet.
    Wrong,
    // The operator's egress policy refuses the `.torrent` URL, so the release can never be fetched, verified or grabbed while the policy stands.
    Refused,
    // The file list could not be read — the fetch failed, was still running at the deadline, or never started.
    Unread(ReleaseView),
}

enum Fetched {
    Bytes(Bytes),
    // A magnet, served in place of the file; it lists no files.
    Magnet,
    // The egress policy refused the URL; nothing was dialled.
    Refused,
    // Nothing usable: the fetch failed or was still running at the deadline.
    Nothing,
    // The deadline had passed, or the host's route could not be built, so nothing was dialled.
    NotStarted,
}

enum Listing {
    Read(FileListing),
    // A magnet served in place of the file, or an NZB naming no audio or video file, or any archive part: only its name can be judged.
    NameOnly,
    // Nothing usable was fetched, or the bytes did not decode.
    Unread,
    // The egress policy refused the URL; nothing was dialled.
    Refused,
}

impl Listing {
    // The parse runs here, after the fetch and outside its deadline.
    fn of(fetched: &Fetched, link: &ListedLink, title: &str) -> Self {
        match (fetched, link) {
            (Fetched::Bytes(bytes), ListedLink::Torrent(_)) => {
                torrent_meta::parse_torrent_meta(bytes).map_or(Self::Unread, Self::Read)
            }
            (Fetched::Bytes(bytes), ListedLink::Nzb(_)) => Nzb::parse(bytes)
                .inspect_err(|unreadable| {
                    tracing::debug!(error = %unreadable, "file-list check: an NZB does not read");
                })
                .ok()
                .map_or(Self::Unread, |nzb| {
                    FileListing::of_nzb(&nzb, title).map_or(Self::NameOnly, Self::Read)
                }),
            (Fetched::Magnet, _) => Self::NameOnly,
            (Fetched::Refused, _) => Self::Refused,
            (Fetched::Nothing | Fetched::NotStarted, _) => Self::Unread,
        }
    }
}

enum HostOwner {
    Indexer(Box<IndexerRecord>),
    // No enabled indexer: the files are fetched cookie-blind.
    Nobody,
    // Whose files they are cannot be told — two enabled indexers share the host, or the indexers could not be read — so no session may be applied and nothing is fetched.
    Unresolved,
}

impl HostOwner {
    // The owner of `url`'s host among `enabled`, unresolved when the enabled indexers could not be read.
    fn of(enabled: Option<&[IndexerRecord]>, url: &url::Url) -> Self {
        match enabled.map(|records| release_fetch::host_match(records, url)) {
            Some(Ok(Some(record))) => Self::Indexer(Box::new(record)),
            Some(Ok(None)) => Self::Nobody,
            Some(Err(err)) => {
                tracing::debug!(error = %err, "file-list check: no single indexer owns the host");
                Self::Unresolved
            }
            None => Self::Unresolved,
        }
    }

    // Whose fetches must run one at a time: the owning indexer's, or the origin's when no indexer owns the host.
    fn queue_key(&self, url: &url::Url) -> String {
        match self {
            Self::Indexer(record) => format!("indexer:{}", record.id),
            Self::Nobody | Self::Unresolved => format!(
                "origin:{}:{}",
                url.host_str().unwrap_or_default().to_ascii_lowercase(),
                url.port_or_known_default().unwrap_or_default(),
            ),
        }
    }
}

enum FetchRoute {
    // The owner's cookie tracker, built once for the pass so every fetch shares one session and one rate limit.
    Tracker(ResolvedGrabbable),
    // A host no cookie tracker serves: fetched cookie-blind.
    Direct,
    // The owner's route could not be built — the host is ambiguous, or the indexer record or its stored session is unusable — so nothing is fetched.
    Unavailable,
}

impl FetchRoute {
    async fn resolve(storage: &Storage, owner: HostOwner, policy: &EgressPolicy) -> Self {
        match owner {
            HostOwner::Indexer(record) => {
                match release_fetch::grabbable_for_record(storage, &record, policy).await {
                    Ok(Some(resolved)) => Self::Tracker(resolved),
                    Ok(None) => Self::Direct,
                    Err(err) => {
                        tracing::debug!(error = %err, "file-list check: the indexer's tracker could not be built");
                        Self::Unavailable
                    }
                }
            }
            HostOwner::Nobody => Self::Direct,
            HostOwner::Unresolved => Self::Unavailable,
        }
    }

    async fn persist_session(&self, storage: &Storage, now_unix: i64) {
        if let Self::Tracker(resolved) = self {
            release_fetch::persist_refreshed_session(storage, resolved, now_unix).await;
        }
    }
}

struct ListingCheck<'pass> {
    policy: &'pass EgressPolicy,
    expected: &'pass ExpectedAlbum,
    fit: Fit,
    purpose: VerifyFor,
    until: Option<Instant>,
}

impl ListingCheck<'_> {
    // Every candidate is judged so before anything else, so the picker never offers one no grab could fetch — whether or not the pass reaches it; a fetch also resolves the host.
    fn permits(&self, url: &url::Url) -> bool {
        let reason = release_fetch::release_url_block_reason(url, self.policy);
        if let Some(reason) = &reason {
            tracing::debug!(%reason, "file-list check: the egress policy refuses a release file's URL");
        }
        reason.is_none()
    }

    async fn run(&self, route: &FetchRoute, pending: PendingListing) -> ListingVerdict {
        let PendingListing {
            rank,
            release,
            link,
        } = pending;
        let fetched = match (&link, route) {
            (_, FetchRoute::Unavailable) => Fetched::NotStarted,
            (ListedLink::Torrent(url), FetchRoute::Tracker(resolved)) => {
                self.within_deadline(release_fetch::fetch_torrent(
                    Some(resolved),
                    url,
                    self.policy,
                ))
                .await
            }
            (ListedLink::Torrent(url), FetchRoute::Direct) => {
                self.within_deadline(release_fetch::fetch_torrent(None, url, self.policy))
                    .await
            }
            // An NZB is fetched by its link alone, with no tracker session.
            (ListedLink::Nzb(url), FetchRoute::Tracker(_) | FetchRoute::Direct) => {
                self.within_deadline(async {
                    release_fetch::fetch_nzb_bytes(url, self.policy)
                        .await
                        .map(Served::File)
                })
                .await
            }
        };
        let listing = Listing::of(&fetched, &link, &release.title);
        let nzb = match &link {
            ListedLink::Nzb(url) => Some(NzbCheck {
                origin: release_fetch::nzb_origin(url),
                dialled: !matches!(fetched, Fetched::NotStarted | Fetched::Refused),
            }),
            ListedLink::Torrent(_) => None,
        };
        let checked = match (self.judge(listing, release), fetched, &link) {
            (Checked::Fits(mut release), Fetched::Bytes(nzb), ListedLink::Nzb(_))
                if self.purpose == VerifyFor::Grab =>
            {
                release.nzb = Some(nzb);
                Checked::Fits(release)
            }
            (checked, ..) => checked,
        };
        ListingVerdict { rank, checked, nzb }
    }

    fn judge(&self, listing: Listing, release: ReleaseView) -> Checked {
        match listing {
            Listing::Refused => Checked::Refused,
            Listing::Unread => Checked::Unread(release),
            Listing::NameOnly => match self.fit {
                Fit::Album => Checked::Fits(release),
                Fit::Pack | Fit::Track => Checked::Wrong,
            },
            Listing::Read(files) => self.judge_files(&files, release),
        }
    }

    fn judge_files(&self, files: &FileListing, mut release: ReleaseView) -> Checked {
        match self.fit {
            Fit::Pack => match files.album_files(self.expected) {
                Some(wanted) => {
                    release.pack_files = match files.selecting(wanted) {
                        FileSelection::Whole => None,
                        FileSelection::Only(wanted) => Some(wanted),
                    };
                    release.pack = true;
                    Checked::Fits(release)
                }
                None => Checked::Wrong,
            },
            Fit::Album if files.holds_album(self.expected) => Checked::Fits(release),
            Fit::Album => Checked::Wrong,
            // One title, the wanted track's; only a file its retag writes lands.
            Fit::Track => match self.expected.track_titles.as_slice() {
                [title] => match files
                    .track_file(title)
                    .filter(|file| album_match::writes_tags(file))
                {
                    Some(file) => {
                        release.track_file = Some(file);
                        Checked::Fits(release)
                    }
                    None => Checked::Wrong,
                },
                _ => Checked::Wrong,
            },
        }
    }

    // Once the deadline has passed nothing is started.
    async fn within_deadline<F>(&self, fetch: F) -> Fetched
    where
        F: Future<Output = Result<Served, SearchServiceError>>,
    {
        let fetched = match self.until {
            None => Some(fetch.await),
            Some(until) => match until.saturating_duration_since(Instant::now()) {
                left if left.is_zero() => return Fetched::NotStarted,
                left => tokio::time::timeout(left, fetch).await.ok(),
            },
        };
        match fetched {
            Some(Ok(Served::File(bytes))) => Fetched::Bytes(bytes),
            Some(Ok(Served::Magnet(_))) => Fetched::Magnet,
            Some(Err(SearchServiceError::ReleaseEgressBlocked(reason))) => {
                tracing::debug!(%reason, "file-list check: the egress policy refuses a release file's URL");
                Fetched::Refused
            }
            // An `.nzb` fetch's error names the link by its origin only.
            Some(Err(err)) => {
                tracing::debug!(error = %err, "file-list check: a release file could not be fetched");
                Fetched::Nothing
            }
            None => Fetched::Nothing,
        }
    }
}

struct VerifyPass<'pass> {
    storage: &'pass Storage,
    check: ListingCheck<'pass>,
    now_unix: i64,
}

impl VerifyPass<'_> {
    async fn first_kept(&self, candidates: Vec<ReleaseView>) -> Vec<ReleaseView> {
        let enabled = if candidates.iter().any(is_fetchable) {
            enabled_indexers(self.storage).await
        } else {
            None
        };
        let mut routes: HashMap<String, FetchRoute> = HashMap::new();
        let mut kept = Vec::new();
        let mut nzb_checks = NzbChecks::default();
        let mut fetched = 0_usize;
        for (rank, release) in candidates.into_iter().enumerate() {
            if release.blocklisted() {
                if self.check.fit == Fit::Album {
                    kept.push(release);
                }
                continue;
            }
            if self.check.fit == Fit::Album
                && matches!(release.release_url(), Ok(ReleaseUrl::Magnet(_)))
            {
                // The engine's pick passes over an unseeded copy while a seeded one
                // is left, so the pass looks on past one.
                let unseeded = release.is_unseeded();
                kept.push(release);
                if !unseeded {
                    break;
                }
                continue;
            }
            let Some(link) = ListedLink::of(&release)
                .filter(|link| fetched < MAX_PACK_CANDIDATES && self.check.permits(link.url()))
            else {
                continue;
            };
            fetched += 1;
            let owner = HostOwner::of(enabled.as_deref(), link.url());
            let route = match routes.entry(owner.queue_key(link.url())) {
                Entry::Occupied(entry) => entry.into_mut(),
                Entry::Vacant(entry) => {
                    entry.insert(FetchRoute::resolve(self.storage, owner, self.check.policy).await)
                }
            };
            let verdict = self
                .check
                .run(
                    route,
                    PendingListing {
                        rank,
                        release,
                        link,
                    },
                )
                .await;
            nzb_checks.count(&verdict);
            if let Checked::Fits(release) = verdict.checked {
                let unseeded = release.is_unseeded();
                kept.push(release);
                if !unseeded {
                    break;
                }
            }
        }
        for route in routes.values() {
            route.persist_session(self.storage, self.now_unix).await;
        }
        nzb_checks.log(self.check.fit);
        kept
    }

    async fn every_kept(&self, candidates: Vec<ReleaseView>) -> Vec<ReleaseView> {
        let mut kept: Vec<(usize, ReleaseView)> = Vec::new();
        let mut listed: Vec<PendingListing> = Vec::new();
        for (rank, release) in candidates.into_iter().enumerate() {
            if self.check.fit == Fit::Album
                && matches!(release.release_url(), Ok(ReleaseUrl::Magnet(_)))
            {
                kept.push((rank, release));
            } else if let Some(link) =
                ListedLink::of(&release).filter(|link| self.check.permits(link.url()))
            {
                listed.push(PendingListing {
                    rank,
                    release,
                    link,
                });
            }
        }
        let unchecked = listed.split_off(listed.len().min(MAX_PACK_CANDIDATES));
        let verdicts: Vec<ListingVerdict> = self
            .check_by_owner(listed)
            .await
            .into_iter()
            .chain(unchecked.into_iter().map(|pending| ListingVerdict {
                rank: pending.rank,
                nzb: match &pending.link {
                    ListedLink::Nzb(url) => Some(NzbCheck {
                        origin: release_fetch::nzb_origin(url),
                        dialled: false,
                    }),
                    ListedLink::Torrent(_) => None,
                },
                checked: Checked::Unread(pending.release),
            }))
            .collect();
        let mut nzb_checks = NzbChecks::default();
        for verdict in &verdicts {
            nzb_checks.count(verdict);
        }
        nzb_checks.log(self.check.fit);
        kept.extend(
            verdicts
                .into_iter()
                .filter_map(|ListingVerdict { rank, checked, .. }| match checked {
                    Checked::Fits(release) => Some((rank, release)),
                    Checked::Unread(release) if self.check.fit == Fit::Album => {
                        Some((rank, release))
                    }
                    Checked::Unread(_) | Checked::Wrong | Checked::Refused => None,
                }),
        );
        kept.sort_by_key(|(rank, _)| *rank);
        kept.into_iter().map(|(_, release)| release).collect()
    }

    async fn check_by_owner(&self, listed: Vec<PendingListing>) -> Vec<ListingVerdict> {
        if listed.is_empty() {
            return Vec::new();
        }
        let enabled = enabled_indexers(self.storage).await;
        let mut queues: Vec<OwnerQueue> = Vec::new();
        for pending in listed {
            let owner = HostOwner::of(enabled.as_deref(), pending.link.url());
            let key = owner.queue_key(pending.link.url());
            match queues.iter_mut().find(|queue| queue.key == key) {
                Some(queue) => queue.listed.push(pending),
                None => queues.push(OwnerQueue {
                    key,
                    owner,
                    listed: vec![pending],
                }),
            }
        }
        let shared = OwnerQueueShared {
            storage: self.storage.clone(),
            policy: self.check.policy.clone(),
            expected: Arc::new(self.check.expected.clone()),
            fit: self.check.fit,
            purpose: self.check.purpose,
            until: self.check.until,
            now_unix: self.now_unix,
        };
        let mut waiting = queues.into_iter();
        let mut running: JoinSet<Vec<ListingVerdict>> = JoinSet::new();
        let mut verdicts = Vec::new();
        loop {
            while running.len() < VERIFY_CONCURRENCY {
                let Some(queue) = waiting.next() else {
                    break;
                };
                running.spawn(shared.clone().check_queue(queue.owner, queue.listed));
            }
            match running.join_next().await {
                None => break,
                Some(Ok(queue_verdicts)) => verdicts.extend(queue_verdicts),
                Some(Err(err)) => log_failed_queue(&err),
            }
        }
        verdicts
    }
}

struct OwnerQueue {
    key: String,
    owner: HostOwner,
    listed: Vec<PendingListing>,
}

// Everything an owner's check task needs, owned so the task can run on its own.
#[derive(Clone)]
struct OwnerQueueShared {
    storage: Storage,
    policy: EgressPolicy,
    expected: Arc<ExpectedAlbum>,
    fit: Fit,
    purpose: VerifyFor,
    until: Option<Instant>,
    now_unix: i64,
}

impl OwnerQueueShared {
    async fn check_queue(
        self,
        owner: HostOwner,
        queue: Vec<PendingListing>,
    ) -> Vec<ListingVerdict> {
        let route = FetchRoute::resolve(&self.storage, owner, &self.policy).await;
        let check = ListingCheck {
            policy: &self.policy,
            expected: &self.expected,
            fit: self.fit,
            purpose: self.purpose,
            until: self.until,
        };
        let mut verdicts = Vec::with_capacity(queue.len());
        for pending in queue {
            verdicts.push(check.run(&route, pending).await);
        }
        route.persist_session(&self.storage, self.now_unix).await;
        verdicts
    }
}

#[derive(Default)]
struct NzbChecks {
    origins: BTreeSet<String>,
    kept: usize,
    wrong: usize,
    unread: usize,
    // Never requested: refused by the egress policy, past the deadline or the candidate budget, or with no route.
    unchecked: usize,
}

impl NzbChecks {
    fn count(&mut self, verdict: &ListingVerdict) {
        if let Some(check) = &verdict.nzb {
            self.origins.insert(check.origin.clone());
            match (check.dialled, &verdict.checked) {
                (false, _) | (true, Checked::Refused) => self.unchecked += 1,
                (true, Checked::Fits(_)) => self.kept += 1,
                (true, Checked::Wrong) => self.wrong += 1,
                (true, Checked::Unread(_)) => self.unread += 1,
            }
        }
    }

    // One line per pass: kept, wrong and unread sum to the NZBs it requested of the indexers' daily downloads.
    fn log(&self, fit: Fit) {
        if !self.origins.is_empty() {
            tracing::info!(
                fit = ?fit,
                kept = self.kept,
                wrong = self.wrong,
                unread = self.unread,
                unchecked = self.unchecked,
                indexers = %self.origins.iter().map(String::as_str).collect::<Vec<_>>().join(", "),
                "NZB file-list check",
            );
        }
    }
}

impl<'a> SearchService<'a> {
    /// The torrent `candidates` whose `.torrent` holds the wanted album in one
    /// folder, in input order, each marked a pack and stamped with the files to
    /// download as its `pack_files` (`None` when they are every audio and video
    /// file it lists). A magnet, an unreadable list or one without the album is
    /// dropped; how far the pass checks is `purpose`'s ([`VerifyFor`]). Never
    /// errors.
    pub(crate) async fn verify_pack_candidates(
        &self,
        candidates: Vec<ReleaseView>,
        expected: &ExpectedAlbum,
        now: Timestamp,
        deadline: Option<Duration>,
        purpose: VerifyFor,
    ) -> Vec<ReleaseView> {
        self.verify(candidates, expected, now, deadline, Fit::Pack, purpose)
            .await
    }

    /// The album-scoped `candidates` whose files can be the wanted album, in
    /// input order: a `.torrent` or NZB whose list holds it, a magnet or an NZB
    /// naming no audio file on its name alone; one whose list could not be
    /// read is kept for the picker only ([`VerifyFor`]), and an NZB a grab
    /// keeps carries its bytes ([`ReleaseView::nzb`]). Never errors.
    pub(crate) async fn verify_album_candidates(
        &self,
        candidates: Vec<ReleaseView>,
        expected: &ExpectedAlbum,
        now: Timestamp,
        deadline: Option<Duration>,
        purpose: VerifyFor,
    ) -> Vec<ReleaseView> {
        self.verify(candidates, expected, now, deadline, Fit::Album, purpose)
            .await
    }

    pub(super) async fn verify(
        &self,
        candidates: Vec<ReleaseView>,
        expected: &ExpectedAlbum,
        now: Timestamp,
        deadline: Option<Duration>,
        fit: Fit,
        purpose: VerifyFor,
    ) -> Vec<ReleaseView> {
        let policy = self.clients.policy();
        let pass = VerifyPass {
            storage: self.storage,
            check: ListingCheck {
                policy: &policy,
                expected,
                fit,
                purpose,
                until: deadline.and_then(|limit| Instant::now().checked_add(limit)),
            },
            now_unix: now.as_second(),
        };
        match purpose {
            VerifyFor::Grab => pass.first_kept(candidates).await,
            VerifyFor::Picker => pass.every_kept(candidates).await,
        }
    }
}

// Only a panic ends one early — the pass never aborts them — so its candidates are lost.
fn log_failed_queue(err: &JoinError) {
    tracing::warn!(error = %err, "file-list check: an indexer's checks ended without verdicts");
}

// The enabled indexer records, or `None` when they cannot be read — no host's owner can then be told, so nothing is fetched.
async fn enabled_indexers(storage: &Storage) -> Option<Vec<IndexerRecord>> {
    storage
        .indexers()
        .list()
        .await
        .inspect_err(|err| {
            tracing::warn!(error = %err, "file-list check: could not read the indexers; fetching nothing");
        })
        .ok()
        .map(|records| records.into_iter().filter(|record| record.enabled).collect())
}

fn is_fetchable(release: &ReleaseView) -> bool {
    !release.blocklisted() && ListedLink::of(release).is_some()
}

#[cfg(test)]
mod tests;
