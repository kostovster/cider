use std::collections::{BTreeSet, HashSet};
use std::time::Duration;

use cider_common::slsk::SlskAddress;
use cider_core::{IndexerCategory, QualityProfile, ReleaseProtocol, TitledAlbum, TrackerKind};
use cider_download::{AlbumFolder, PeerFile, ReleaseUrl};
use cider_storage::JudgedRelease;
use cider_storage::repo::search_outcome::SAMPLE_TITLES;
use jiff::Timestamp;
use tokio::time::Instant;

use crate::album_match::{Credit, ExpectedAlbum, SoulseekQuery};
use crate::error::SearchServiceError;
use crate::orchestrator::SearchTarget;
use crate::release_fetch;
use crate::release_order::ReleaseOrder;

use super::SearchService;
use super::listing_check::VerifyFor;
use super::release_view::ReleaseView;
use super::search_result::{IndexerFailures, TargetedSearch, UnmatchedRelease};
use super::soulseek::SoulseekAlbumSearch;

/// What one album's candidate search asks for.
pub struct AlbumRequest<'request> {
    /// The album, whose name its own torrents carry and whose artist and title
    /// the Soulseek leg asks for.
    pub album: TitledAlbum<'request>,
    /// The album's library id, whose wanted tracks a folder or a pack holds.
    pub album_id: i64,
    /// Whose name a Soulseek folder of a small album must carry.
    pub credit: &'request Credit,
    /// The query the torrent and Usenet legs send.
    pub album_query: &'request str,
    /// The library titles the album legs' promo cliff exempts.
    pub album_target: &'request SearchTarget,
    /// The query the artist-pack fallback sends.
    pub artist_query: &'request str,
    /// The library titles the fallback's promo cliff exempts.
    pub artist_target: &'request SearchTarget,
    /// The torrent legs' categories.
    pub categories: &'request BTreeSet<IndexerCategory>,
    /// The profile its candidates rank under.
    pub profile: &'request QualityProfile,
    /// The peer folders open grabs hold; such a folder is no candidate.
    pub held: &'request HashSet<PeerFolder>,
    /// Whom the search answers.
    pub purpose: CandidatesFor<'request>,
}

/// Whom an album's candidate search answers, and what its legs may spend.
pub enum CandidatesFor<'request> {
    /// The operator's picker: every release it cannot rule out. The torrent
    /// search keeps its own per-indexer cap; every other leg runs in what is
    /// left of `budget`, and the artist-pack search is given up `grace` past it.
    Picker {
        budget: Duration,
        /// How long past the budget the artist-pack search is waited for.
        grace: Duration,
    },
    /// An automatic grab: the releases it may take, every leg in what is left
    /// of `deadline` (`None` leaves each leg its own cap), with the album's
    /// `judged` releases kept unchecked.
    Grab {
        judged: &'request JudgedReleases,
        deadline: Option<Duration>,
    },
}

impl CandidatesFor<'_> {
    const fn deadline(&self) -> Option<Duration> {
        match self {
            Self::Picker { budget, .. } => Some(*budget),
            Self::Grab { deadline, .. } => *deadline,
        }
    }

    const fn torrent_budget(&self, left: Option<Duration>) -> Option<Duration> {
        match self {
            Self::Picker { .. } => None,
            Self::Grab { .. } => left,
        }
    }

    const fn verify_for(&self) -> VerifyFor {
        match self {
            Self::Picker { .. } => VerifyFor::Picker,
            Self::Grab { .. } => VerifyFor::Grab,
        }
    }

    // A judged copy is never grabbed, so it is never checked: a grab's check
    // stops at the first copy it keeps, and a judged one there would hide every
    // copy below it.
    fn set_aside_judged(&self, releases: Vec<ReleaseView>) -> JudgedSplit {
        match self {
            Self::Picker { .. } => JudgedSplit {
                judged: Vec::new(),
                unjudged: releases,
            },
            Self::Grab { judged, .. } => judged.split(releases),
        }
    }

    fn artist_pack_window(&self, left: Option<Duration>) -> Option<Duration> {
        match self {
            Self::Picker { grace, .. } => left.map(|left| left.saturating_add(*grace)),
            Self::Grab { .. } => None,
        }
    }
}

/// What one album's candidate search found.
pub struct AlbumCandidates {
    /// The album's candidates, best first; a judged release among them
    /// unchecked.
    pub kept: Vec<ReleaseView>,
    /// How many album-scoped torrent releases passed scoring.
    pub found: usize,
    /// How many of those the album-name rule let through.
    pub named: usize,
    /// The titles of the first of the releases `found` counts.
    pub sample_titles: Vec<String>,
    /// The torrent releases scoring refused and the Soulseek folders that are
    /// not the album.
    pub refused: usize,
    /// The torrent releases dropped for a parser-gap-suspect reason and the
    /// Soulseek folders that are not the album.
    pub unmatched: Vec<UnmatchedRelease>,
    /// The indexers that failed or timed out, and whether any answered.
    pub failures: IndexerFailures,
    /// The leg that failed, after which the search stopped.
    pub failed_leg: Option<FailedLeg>,
}

/// A leg of an album's candidate search that failed.
#[derive(Debug)]
pub enum FailedLeg {
    /// The Soulseek leg; the artist-pack fallback did not run.
    Soulseek(SearchServiceError),
    /// The artist-pack fallback.
    ArtistPack(SearchServiceError),
}

impl FailedLeg {
    #[must_use]
    pub fn into_error(self) -> SearchServiceError {
        match self {
            Self::Soulseek(err) | Self::ArtistPack(err) => err,
        }
    }
}

struct ArtistPacks {
    kept: Vec<ReleaseView>,
    failures: IndexerFailures,
}

struct AlbumReleases {
    kept: Vec<ReleaseView>,
    named: usize,
}

impl SearchService<'_> {
    /// `request`'s album candidates: its torrents named for it whose file lists
    /// can hold it and its Soulseek folders `held` does not name, ranked
    /// together, else the artist's torrent packs that hold it. A Soulseek or
    /// artist-pack leg that fails ends the search there, named in `failed_leg`.
    ///
    /// # Errors
    /// [`SearchServiceError`] when the torrent search fails or the album's
    /// tracks cannot be read.
    pub async fn album_candidates(
        &self,
        request: &AlbumRequest<'_>,
        now: Timestamp,
    ) -> Result<AlbumCandidates, SearchServiceError> {
        let started = Instant::now();
        let deadline = request.purpose.deadline();
        let remaining = || deadline.map(|limit| limit.saturating_sub(started.elapsed()));
        // With no wanted track title there is nothing to match a folder or a
        // pack against, so the album is judged by its torrents' names alone.
        let expected = ExpectedAlbum::wanted(self.storage, request.album_id).await?;
        let soulseek_leg = async {
            if expected.track_titles.is_empty() {
                Ok(SoulseekAlbumSearch::default())
            } else {
                self.search_soulseek_albums(
                    &SoulseekQuery::of(request.album.artist, request.album.title),
                    &expected,
                    request.credit,
                    request.profile,
                    request.album_target,
                    remaining(),
                )
                .await
            }
        };
        let torrent_service = self.within(request.purpose.torrent_budget(remaining()));
        let torrent_leg = torrent_service.music_search(
            request.album_query,
            request.categories,
            request.profile,
            request.album_target,
        );
        let (torrents, soulseek) = tokio::join!(torrent_leg, soulseek_leg);
        let torrents = torrents?;
        let found = torrents.kept.len();
        let sample_titles = torrents
            .kept
            .iter()
            .take(SAMPLE_TITLES)
            .map(|release| release.title.clone())
            .collect();
        let mut refused = torrents.refused;
        let mut unmatched = torrents.unmatched;
        let mut failures = torrents.failures;
        let JudgedSplit { judged, unjudged } = request.purpose.set_aside_judged(torrents.kept);
        // The name and file-list checks run before the Soulseek merge, so a
        // search whose every torrent was another album still reaches the
        // artist's packs.
        let AlbumReleases { mut kept, named } = self
            .album_releases(
                unjudged,
                request.album,
                &expected,
                now,
                remaining(),
                request.purpose.verify_for(),
            )
            .await;
        kept.extend(judged);
        let mut failed_leg = None;
        match soulseek {
            Err(err) => failed_leg = Some(FailedLeg::Soulseek(err)),
            Ok(soulseek) => {
                refused += soulseek.unmatched.len();
                unmatched.extend(soulseek.unmatched);
                failures = failures.merge(soulseek.failures);
                merge_folders(&mut kept, soulseek.kept, request.held);
                if kept.is_empty()
                    && !expected.track_titles.is_empty()
                    && !remaining().is_some_and(|left| left.is_zero())
                {
                    match self.artist_packs(request, &expected, now, remaining).await {
                        Ok(Some(packs)) => {
                            kept = packs.kept;
                            failures = failures.merge(packs.failures);
                        }
                        Ok(None) => tracing::warn!(
                            album_id = request.album_id,
                            "artist-level pack fallback ran out of the search budget; returning the album-scoped result",
                        ),
                        Err(err) => failed_leg = Some(FailedLeg::ArtistPack(err)),
                    }
                }
            }
        }
        Ok(AlbumCandidates {
            kept,
            found,
            named,
            sample_titles,
            refused,
            unmatched,
            failures,
            failed_leg,
        })
    }

    /// A music search for `query` under `categories`, ranked under
    /// `profile`, each indexer cut at this service's budget.
    ///
    /// # Errors
    /// [`SearchServiceError::Storage`] on a persistence failure.
    pub async fn music_search(
        &self,
        query: &str,
        categories: &BTreeSet<IndexerCategory>,
        profile: &QualityProfile,
        target: &SearchTarget,
    ) -> Result<TargetedSearch, SearchServiceError> {
        self.search_targeted_diagnosed(query, categories, &[], profile.clone(), target.clone())
            .await
    }

    fn within(&self, budget: Option<Duration>) -> Self {
        Self::new(self.storage, self.clients.clone()).with_budget(budget)
    }

    async fn album_releases(
        &self,
        releases: Vec<ReleaseView>,
        album: TitledAlbum<'_>,
        expected: &ExpectedAlbum,
        now: Timestamp,
        deadline: Option<Duration>,
        purpose: VerifyFor,
    ) -> AlbumReleases {
        let candidates = releases.len();
        let named: Vec<ReleaseView> = releases
            .into_iter()
            .filter(|release| cider_core::release_names_the_album(album, &release.title))
            .collect();
        let named_count = named.len();
        let kept = if expected.track_titles.is_empty() {
            named
        } else {
            self.verify_album_candidates(named, expected, now, deadline, purpose)
                .await
        };
        // `named` tells the two drops apart: 0 is the name rule refusing every
        // release; more is the file-list check (or its budget) refusing those.
        if 0 < candidates && kept.is_empty() {
            tracing::info!(
                artist = album.artist,
                album = album.title,
                candidates,
                named = named_count,
                "music search kept no torrent candidate as the wanted album",
            );
        }
        AlbumReleases {
            kept,
            named: named_count,
        }
    }

    // The artist search's own unmatched releases are another scope's and stay
    // out of the album's tally.
    async fn artist_packs<R>(
        &self,
        request: &AlbumRequest<'_>,
        expected: &ExpectedAlbum,
        now: Timestamp,
        remaining: R,
    ) -> Result<Option<ArtistPacks>, SearchServiceError>
    where
        R: Fn() -> Option<Duration>,
    {
        // Only a pack is ever grabbed from the artist's releases, and an NZB is
        // never one, so no Usenet indexer is asked.
        let artist_service = Self {
            joins: serves_torrents,
            ..self.within(remaining())
        };
        let search = artist_service.music_search(
            request.artist_query,
            request.categories,
            request.profile,
            request.artist_target,
        );
        let searched = match request.purpose.artist_pack_window(remaining()) {
            None => Some(search.await),
            Some(window) => tokio::time::timeout(window, search).await.ok(),
        };
        match searched {
            None => Ok(None),
            Some(Err(err)) => Err(err),
            Some(Ok(fallback)) => {
                let JudgedSplit { judged, unjudged } =
                    request.purpose.set_aside_judged(fallback.kept);
                let mut kept = self
                    .verify_pack_candidates(
                        unjudged,
                        expected,
                        now,
                        remaining(),
                        request.purpose.verify_for(),
                    )
                    .await;
                kept.extend(judged);
                Ok(Some(ArtistPacks {
                    kept,
                    failures: fallback.failures,
                }))
            }
        }
    }
}

const fn serves_torrents(kind: TrackerKind) -> bool {
    matches!(kind.protocol(), ReleaseProtocol::Torrent)
}

// One open Soulseek grab per folded peer folder: a folder an open grab holds
// shares that grab's batch handle. A search that kept no folder skips the
// re-rank, so a torrent-only result keeps its order exactly.
fn merge_folders(
    kept: &mut Vec<ReleaseView>,
    folders: Vec<ReleaseView>,
    held: &HashSet<PeerFolder>,
) {
    let free: Vec<ReleaseView> = folders
        .into_iter()
        .filter(|folder| {
            !peer_folder(&folder.download_url).is_some_and(|folder| held.contains(&folder))
        })
        .collect();
    if !free.is_empty() {
        kept.extend(free);
        kept.sort_by_key(ReleaseOrder::of_view);
    }
}

/// A Soulseek peer and one of its folders.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct PeerFolder(SlskAddress);

impl PeerFolder {
    // The album folder's own name, a disc folder's its album's.
    fn name(&self) -> &str {
        AlbumFolder::of(&self.0.path).name()
    }
}

/// The folded album folder of the peer file link `uri` names, as the handle
/// of its one-file batch names it.
#[must_use]
pub fn peer_file_folder(uri: &str) -> Option<PeerFolder> {
    let Ok(ReleaseUrl::PeerFolder { peer, remote_dir }) = release_fetch::parse_release_url(uri)
    else {
        return None;
    };
    let file = PeerFile::of(&remote_dir)?;
    Some(PeerFolder(SlskAddress::folder(
        peer,
        AlbumFolder::of(file.folder()).album(),
    )))
}

/// The peer folder the folder link or batch handle `uri` names.
#[must_use]
pub fn peer_folder(uri: &str) -> Option<PeerFolder> {
    let Ok(ReleaseUrl::PeerFolder { peer, remote_dir }) = release_fetch::parse_release_url(uri)
    else {
        return None;
    };
    // A folder address, trimmed as the batch handle's is, so a folder candidate's link and the handle its grab recorded compare equal.
    Some(PeerFolder(SlskAddress::folder(peer, &remote_dir)))
}

/// The releases a music matcher already judged for one album.
pub struct JudgedReleases {
    release_ids: HashSet<String>,
    peer_folders: HashSet<PeerFolder>,
    // Many peers share one rip under one folder name, so a folder the album
    // imported is a verdict on every peer's copy of it.
    imported_folder_names: HashSet<String>,
}

impl JudgedReleases {
    #[must_use]
    pub fn new(judged: Vec<JudgedRelease>) -> Self {
        let mut peer_folders = HashSet::new();
        let mut imported_folder_names = HashSet::new();
        for release in &judged {
            if let Some(folder) = release.external_id.as_deref().and_then(peer_folder) {
                if release.imported {
                    imported_folder_names.insert(folder.name().to_owned());
                }
                peer_folders.insert(folder);
            }
        }
        Self {
            release_ids: judged
                .into_iter()
                .map(|release| release.release_id)
                .collect(),
            peer_folders,
            imported_folder_names,
        }
    }

    /// Whether `release` is one of them: the same release id, on Soulseek the
    /// same peer and folder, or any peer's folder of the name of a folder the
    /// album imported.
    #[must_use]
    pub fn contains(&self, release: &ReleaseView) -> bool {
        self.release_ids.contains(&release.release_id)
            || peer_folder(&release.download_url).is_some_and(|folder| {
                self.imported_folder_names.contains(folder.name())
                    || self.peer_folders.contains(&folder)
            })
    }

    fn split(&self, releases: Vec<ReleaseView>) -> JudgedSplit {
        let (judged, unjudged) = releases
            .into_iter()
            .partition(|release| self.contains(release));
        JudgedSplit { judged, unjudged }
    }
}

struct JudgedSplit {
    judged: Vec<ReleaseView>,
    unjudged: Vec<ReleaseView>,
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashSet};

    use cider_core::{ReleaseProtocol, SourceSignals};

    use super::{ReleaseView, merge_folders};
    use crate::service::ScoreView;

    // The loop grabs the first candidate, so a torrent-only result keeps the
    // order the verify pass gave it: a verified copy stays ahead of a judged
    // one scoring higher until a free folder joins the list.
    #[test]
    fn the_album_candidates_are_reordered_only_once_a_free_folder_joins_them() {
        let verified = view("verified", "magnet:?xt=urn:btih:verified", 900, None);
        let judged = view("judged", "magnet:?xt=urn:btih:judged", 1000, None);
        let folder = ReleaseView {
            protocol: ReleaseProtocol::Soulseek,
            ..view(
                "folder",
                "slsk://peer/Music%5CAlbum",
                950,
                Some(SourceSignals {
                    free_slot: true,
                    avg_speed_bps: 1,
                    queue_len: 0,
                }),
            )
        };
        let mut alone = vec![verified.clone(), judged.clone()];
        let mut merged = vec![verified, judged];

        merge_folders(&mut alone, Vec::new(), &HashSet::new());
        merge_folders(&mut merged, vec![folder], &HashSet::new());

        assert_eq!(
            (
                vec!["verified", "judged"],
                vec!["judged", "folder", "verified"]
            ),
            (ids(&alone), ids(&merged)),
            "no free folder leaves the torrents' order; a free folder orders the whole list",
        );
    }

    #[test]
    fn a_soulseek_flac_folder_outranks_a_usenet_mp3_post_and_a_usenet_flac_post_outranks_it() {
        let ranked =
            |id: &str, url: &str, protocol, quality: &str, tier: i32, total: i32| ReleaseView {
                protocol,
                quality: quality.to_owned(),
                score: ScoreView {
                    total,
                    components: BTreeMap::from([("tier".to_owned(), tier)]),
                },
                ..view(id, url, total, None)
            };
        let usenet_mp3 = ranked(
            "usenet-mp3",
            "https://indexer.invalid/1.nzb",
            ReleaseProtocol::Usenet,
            "Mp3_320",
            990,
            1010,
        );
        let usenet_flac = ranked(
            "usenet-flac",
            "https://indexer.invalid/2.nzb",
            ReleaseProtocol::Usenet,
            "Flac",
            1000,
            1020,
        );
        let folder = ReleaseView {
            source_signals: Some(SourceSignals {
                free_slot: true,
                avg_speed_bps: 1,
                queue_len: 0,
            }),
            ..ranked(
                "folder-flac",
                "slsk://peer/Music%5CAlbum",
                ReleaseProtocol::Soulseek,
                "Flac",
                1000,
                1000,
            )
        };
        let mut kept = vec![usenet_mp3, usenet_flac];

        merge_folders(&mut kept, vec![folder], &HashSet::new());

        assert_eq!(
            vec!["usenet-flac", "folder-flac", "usenet-mp3"],
            ids(&kept),
            "the better audio tier always wins; within it the higher total, so Usenet's \
             availability leads the folder",
        );
    }

    fn view(id: &str, url: &str, total: i32, signals: Option<SourceSignals>) -> ReleaseView {
        ReleaseView {
            release_id: id.to_owned(),
            title: format!("Artist - Album {id}"),
            download_url: url.to_owned(),
            protocol: ReleaseProtocol::Torrent,
            size_bytes: 100,
            seeders: None,
            leechers: None,
            quality: "flac".to_owned(),
            published_at: 0,
            categories: vec![3040],
            served_by: "primary".to_owned(),
            indexers: vec!["primary".to_owned()],
            score: ScoreView {
                total,
                components: BTreeMap::new(),
            },
            source_signals: signals,
            imdb_id: None,
            source: None,
            languages: None,
            expected_audio_count: None,
            soulseek_match: None,
            pack_files: None,
            track_file: None,
            nzb: None,
            audio_extensions: None,
            pack: false,
            blocklisted: false,
        }
    }

    fn ids(views: &[ReleaseView]) -> Vec<&str> {
        views.iter().map(|view| view.release_id.as_str()).collect()
    }
}
