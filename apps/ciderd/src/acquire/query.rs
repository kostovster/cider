//! The TV query type, the sources a leg's search may ask and the
//! blocklist-aware release picker shared by every acquisition strategy.
//!
//! What the search is *for* — the library titles, the prerelease flag — is
//! not here: it belongs to the sub-scope, not to one of its several queries,
//! and lives in `SearchTarget`.

use std::collections::BTreeSet;
use std::pin::Pin;

use cider_core::MediaType;
use cider_download::ReleaseUrlKind;
use cider_indexers::IndexerCategory;
use cider_search::{ReleaseView, TvSearch};
use cider_storage::{IndexerRecord, Storage, StorageError};

/// One outbound TV search request.
pub struct AcquisitionQuery {
    /// The free-text query (`"Breaking Bad S03E07"`, `"Breaking Bad S03"`,
    /// `"Breaking Bad"`).
    pub text: String,
    /// The categories the search scopes to; an empty set searches every
    /// category.
    pub categories: BTreeSet<IndexerCategory>,
    /// Structured season/episode context for a torznab `tvsearch`; `None` for
    /// a plain `t=search`.
    pub tv: Option<TvSearch>,
}

/// The indexer categories one leg's searches scope to.
pub struct SearchCategories {
    leg: MediaType,
    categories: &'static [IndexerCategory],
}

impl SearchCategories {
    /// TV: HD, UHD, anime.
    pub const TV: Self = Self {
        leg: MediaType::Tv,
        categories: &[
            IndexerCategory::TVHD,
            IndexerCategory::TVUHD,
            IndexerCategory::TVAnime,
        ],
    };
    /// Movies: foreign, HD, UHD, Blu-ray.
    pub const MOVIES: Self = Self {
        leg: MediaType::Movies,
        categories: &[
            IndexerCategory::MoviesForeign,
            IndexerCategory::MoviesHD,
            IndexerCategory::MoviesUHD,
            IndexerCategory::MoviesBluray,
        ],
    };
    /// Music: MP3, lossless.
    pub const MUSIC: Self = Self {
        leg: MediaType::Music,
        categories: &[IndexerCategory::MusicMP3, IndexerCategory::MusicLossless],
    };

    /// The categories a search of this leg takes.
    pub fn set(&self) -> BTreeSet<IndexerCategory> {
        self.categories.iter().copied().collect()
    }

    fn served_by(&self, record: &IndexerRecord) -> bool {
        if cider_search::joins_torrent_fan_out(record.kind) {
            record
                .categories
                .iter()
                .any(|category| self.categories.contains(category))
        } else {
            cider_search::searched_for(self.leg, record.kind)
        }
    }
}

/// The enabled indexers a search of `categories` asks: each serving them, and
/// none out for a cause only a probe ends.
///
/// # Errors
/// [`StorageError`] when the indexers cannot be read.
pub async fn search_sources(
    storage: &Storage,
    categories: &SearchCategories,
) -> Result<Vec<IndexerRecord>, StorageError> {
    Ok(storage
        .indexers()
        .list()
        .await?
        .into_iter()
        // A row waiting out a rate limit or timeouts stays a source, so its
        // searches still record that no source was available.
        .filter(|record| {
            record.enabled
                && categories.served_by(record)
                && record
                    .sit_out
                    .as_ref()
                    .is_none_or(|run| run.cause().is_search_cleared())
        })
        .collect())
}

/// The first ranked release that both satisfies `accept` and is not blocklisted,
/// or `None` when every candidate is rejected.
///
/// The blocklist verdict is [`ReleaseView::blocklisted`], stamped onto every
/// candidate by the search that produced it — a snapshot of the blocklist
/// as of that search, not a fresh read.
///
/// A candidate its indexer reports no seeders for is passed over for the first
/// one that may have some (an unreported count keeps its rank), and picked only
/// when no other is left: a torrent nobody seeds stalls, and its retirement
/// blocklists it and backs the target off.
pub fn pick(
    candidates: &[ReleaseView],
    accept: impl Fn(&ReleaseView) -> bool,
) -> Option<&ReleaseView> {
    let mut grabbable = candidates
        .iter()
        .filter(|release| accept(release) && !release.blocklisted());
    grabbable.next().map(|first| {
        if first.is_unseeded() {
            grabbable
                .find(|release| !release.is_unseeded())
                .unwrap_or(first)
        } else {
            first
        }
    })
}

/// The transport a grab sends `release` over, or `None` for a link no grab
/// accepts.
pub fn release_url_kind(release: &ReleaseView) -> Option<ReleaseUrlKind> {
    release
        .release_url()
        .ok()
        .map(|release_url| ReleaseUrlKind::from(&release_url))
}

/// The transports no enabled download client that builds takes, among those a
/// set of candidates is sent over.
pub struct Unserviceable(Vec<ReleaseUrlKind>);

impl Unserviceable {
    /// The transports of `releases` that `accepts_any` says no client takes,
    /// asking once per transport.
    ///
    /// # Errors
    /// The first error `accepts_any` answers.
    pub async fn among<'clients, E>(
        releases: &[ReleaseView],
        accepts_any: impl Fn(
            ReleaseUrlKind,
        )
            -> Pin<Box<dyn Future<Output = Result<bool, E>> + Send + 'clients>>,
    ) -> Result<Self, E> {
        // `accepts_any` hands back a boxed `Send` future rather than being an
        // async closure: an async closure's future cannot be required `Send`,
        // and the engine's search must stay `Send` to run on the loop's task.
        let mut asked = Vec::new();
        let mut refused = Vec::new();
        for kind in releases.iter().filter_map(release_url_kind) {
            if asked.contains(&kind) {
                continue;
            }
            asked.push(kind);
            if !accepts_any(kind).await? {
                refused.push(kind);
            }
        }
        Ok(Self(refused))
    }

    /// Whether no client takes `release`; never for a link no grab accepts.
    pub fn refuses(&self, release: &ReleaseView) -> bool {
        release_url_kind(release).is_some_and(|kind| self.0.contains(&kind))
    }
}

#[cfg(test)]
mod test;
