//! The item search: the copies of one track, from whatever release holds it,
//! on the indexers whose links list their files and on Soulseek.

use std::collections::{BTreeSet, HashSet};
use std::time::{Duration, Instant};

use cider_core::{IndexerCategory, QualityProfile, TrackerKind};
use jiff::Timestamp;

use crate::album_match::{self, ExpectedAlbum, SoulseekQuery, TrackCandidate, WantedTrack};
use crate::error::SearchServiceError;
use crate::orchestrator::SearchTarget;
use crate::release_order::ReleaseOrder;
use crate::scoring::MarkerScope;

use super::SearchService;
use super::listing_check::{Fit, VerifyFor};
use super::release_view::{Barred, GrabFiles, ReleaseView};
use super::search_result::{IndexerFailures, UnmatchedRelease};
use super::soulseek::{self, LegViews, SoulseekFind};

/// What one item search asks for.
pub struct TrackRequest<'request> {
    /// The query the indexer leg sends; the Soulseek leg asks for the wanted
    /// track's artist and title.
    pub query: &'request str,
    /// The indexer leg's categories.
    pub categories: &'request BTreeSet<IndexerCategory>,
    pub wanted: &'request WantedTrack,
    /// The profile its copies rank under.
    pub profile: &'request QualityProfile,
    /// The library titles the promo cliff exempts.
    pub target: &'request SearchTarget,
    /// The release ids already judged for the track; such a release is kept
    /// without its file list being read.
    pub judged: &'request HashSet<String>,
    /// The deadline the whole search runs under; `None` leaves each leg its
    /// own.
    pub deadline: Option<Duration>,
}

/// What one item search found.
#[derive(Debug)]
pub struct TrackSearch {
    /// The copies that can be the track, best first. A copy reads blocklisted
    /// when a temporary or permanent entry bars it or, on Soulseek, its album
    /// folder; a matcher entry bars none.
    pub kept: Vec<ReleaseView>,
    /// How many releases and Soulseek files the indexers answered with.
    pub found: usize,
    /// Torrent releases dropped for a parser-gap-suspect reason.
    pub unmatched: Vec<UnmatchedRelease>,
    /// The indexers that failed or timed out, and whether any answered.
    pub failures: IndexerFailures,
}

impl SearchService<'_> {
    /// The copies of `request`'s track on the indexers whose links are
    /// `.torrent` or NZB files, each one's file list holding the track's file,
    /// and the Soulseek files that can be the track; never a magnet or an NZB
    /// naming no audio file.
    ///
    /// # Errors
    /// [`SearchServiceError::Storage`] when the indexers, the blocklist or a
    /// match-time count cannot be read or written.
    pub async fn search_track(
        &self,
        request: &TrackRequest<'_>,
    ) -> Result<TrackSearch, SearchServiceError> {
        let started = Instant::now();
        let remaining = || {
            request
                .deadline
                .map(|limit| limit.saturating_sub(started.elapsed()))
        };
        let mut found = self.track_torrents(request, remaining()).await?;
        let soulseek = self.track_files(request, remaining()).await?;
        found.found += soulseek.found;
        found.kept.extend(soulseek.kept);
        found.failures = found.failures.merge(soulseek.failures);
        found.kept.sort_by_key(ReleaseOrder::of_view);
        Ok(found)
    }

    async fn track_torrents(
        &self,
        request: &TrackRequest<'_>,
        deadline: Option<Duration>,
    ) -> Result<TrackSearch, SearchServiceError> {
        let now = Timestamp::now();
        let started = Instant::now();
        let searched = Self {
            storage: self.storage,
            clients: self.clients.clone(),
            budget: deadline,
            joins: TrackerKind::lists_files,
        }
        .targeted(
            request.query,
            request.categories,
            &[],
            request.profile.clone(),
            request.target.clone(),
            Barred::ForATrack { folder: None },
        )
        .await?;
        let found = searched.kept.len() + searched.refused;
        let (judged, unjudged): (Vec<ReleaseView>, Vec<ReleaseView>) = searched
            .kept
            .into_iter()
            .filter(|release| !request.wanted.names_another_version(&release.title))
            .partition(|release| request.judged.contains(&release.release_id));
        let mut kept = self
            .verify(
                unjudged,
                &ExpectedAlbum {
                    track_titles: vec![request.wanted.title.clone()],
                },
                now,
                deadline.map(|limit| limit.saturating_sub(started.elapsed())),
                Fit::Track,
                VerifyFor::Grab,
            )
            .await;
        kept.extend(judged);
        Ok(TrackSearch {
            kept,
            found,
            unmatched: searched.unmatched,
            failures: searched.failures,
        })
    }

    async fn track_files(
        &self,
        request: &TrackRequest<'_>,
        deadline: Option<Duration>,
    ) -> Result<TrackSearch, SearchServiceError> {
        let leg = self
            .soulseek_leg(
                &SoulseekQuery::of(&request.wanted.artist, &request.wanted.title),
                deadline,
                |releases| {
                    album_match::match_track_files(
                        releases,
                        request.wanted,
                        &request.profile.ranked_tiers(),
                    )
                },
                |candidate, views| track_view(candidate, request.profile, request.target, views),
            )
            .await?;
        Ok(TrackSearch {
            kept: leg.kept,
            found: leg.releases.len(),
            unmatched: Vec::new(),
            failures: leg.failures,
        })
    }
}

fn track_view(
    candidate: &TrackCandidate,
    profile: &QualityProfile,
    target: &SearchTarget,
    views: LegViews<'_>,
) -> ReleaseView {
    // Peer-authored, and it reaches `ReleaseView.title` on the wire.
    let title: String = candidate
        .filename
        .chars()
        .filter(|ch| !ch.is_control())
        .collect();
    let mut view = soulseek::soulseek_view(
        SoulseekFind {
            title: &title,
            download_url: &candidate.download_url,
            size_bytes: candidate.size_bytes,
            source_signals: candidate.source_signals,
            tier: candidate.tier,
            matched: &candidate.matched,
            barred: Barred::ForATrack {
                folder: Some(&candidate.folder_url),
            },
        },
        profile,
        views,
        MarkerScope::for_search(target.titles(), &title),
    );
    view.files = GrabFiles::Track(candidate.filename.clone());
    view
}

#[cfg(test)]
mod tests;
