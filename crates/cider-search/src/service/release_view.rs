//! One ranked release as a search serves it.

use std::collections::{BTreeSet, HashMap, HashSet};

use bytes::Bytes;
use cider_common::hex;
use cider_core::{
    ImdbId, QualityTier, ReleaseLanguages, ReleaseProtocol, SoulseekMatch, Source, SourceSignals,
};
use cider_download::{FileSelection, ReleaseUrl};
use cider_indexers::{IndexerId, Release};
use cider_storage::BlocklistSnapshot;
use serde::{Deserialize, Serialize, Serializer};
use sha2::{Digest as _, Sha256};
use url::Url;
use utoipa::ToSchema;
use utoipa::openapi::{ObjectBuilder, Type};

use crate::error::SearchServiceError;
use crate::orchestrator::RankedRelease;
use crate::release_fetch;
use crate::release_order::ReleaseOrder;
use crate::scoring::MatchScore;

const PACK_FLAG_DESCRIPTION: &str = "\
    Whether the artist pack fallback chose this candidate: a grab of it\n\
    downloads only the wanted album's files.";

/// The score breakdown, in a wire shape (component name → contribution).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ScoreView {
    /// Sum of every component contribution.
    pub total: i32,
    /// Per-component contribution keyed by stable component name.
    pub components: std::collections::BTreeMap<String, i32>,
}

impl From<&MatchScore> for ScoreView {
    fn from(score: &MatchScore) -> Self {
        Self {
            total: score.total,
            components: score
                .components
                .iter()
                .map(|(key, value)| ((*key).to_owned(), *value))
                .collect(),
        }
    }
}

/// One ranked release in a wire shape. Its download URL may carry the
/// indexer's API key; a view is served only on admin surfaces.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ReleaseView {
    /// Stable content-derived id (SHA-256 of `download_url`). Lets the SPA
    /// correlate a result without a server-side cache.
    pub release_id: String,
    /// Raw release title.
    pub title: String,
    /// Magnet, `.torrent`, `.nzb` or `slsk://` URL — the download target.
    pub download_url: String,
    /// The network the release is downloaded over. Never serialised.
    #[serde(skip)]
    pub protocol: ReleaseProtocol,
    /// Total release size in bytes.
    pub size_bytes: u64,
    /// Seeder count, when the tracker reported it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seeders: Option<u32>,
    /// Leecher count, when the tracker reported it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leechers: Option<u32>,
    /// Resolved quality-tier discriminant for this release.
    #[schema(value_type = String)]
    pub quality: QualityTier,
    /// Publication time as reported by the tracker, Unix seconds. Matches
    /// the project's `i64`-timestamp wire convention (see the config views).
    pub published_at: i64,
    /// Newznab numeric category codes this release belongs to.
    pub categories: Vec<u16>,
    /// The indexer whose copy this is: it served `download_url`, and a grab of
    /// the release is labelled with it.
    pub served_by: String,
    /// Indexer instance ids that returned this release.
    pub indexers: Vec<String>,
    /// The score breakdown against the active profile.
    pub score: ScoreView,
    /// Peer ranking signals for a Soulseek-sourced candidate,
    /// read only to order releases of equal score. `None` for torrent
    /// releases. In-process only — `#[serde(skip)]` because the SPA never
    /// re-ranks, so this stays off the wire and out of the OpenAPI schema.
    #[serde(skip)]
    pub source_signals: Option<SourceSignals>,
    /// The IMDb title the indexer tagged this release with, when it supplies
    /// one — an uploader's claim the movie acceptance predicate reads as
    /// evidence against a different film. In-process only — `#[serde(skip)]`,
    /// like `source_signals`: nothing on the wire reads it, so it stays out of
    /// the OpenAPI schema.
    #[serde(skip)]
    pub imdb_id: Option<ImdbId>,
    /// The source the release name states, if any. Never serialized.
    #[serde(skip)]
    pub source: Option<Source>,
    /// The audio languages and markers the release name states, if any. Never
    /// serialized.
    #[serde(skip)]
    pub languages: Option<ReleaseLanguages>,
    /// The album's expected audio-file count for a Soulseek candidate.
    /// `None` for torrents. Informational search output: the grab-time
    /// count gate no longer reads a client-echoed value — the server persists this
    /// count at match time and looks it up by `release_id` at grab — so
    /// this field is display metadata, not a trust input the grab reads back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_audio_count: Option<u32>,
    /// What the search matched of a Soulseek candidate; `None` for every other
    /// candidate. Never serialized.
    #[serde(skip)]
    pub soulseek_match: Option<SoulseekMatch>,
    /// The audio file a grab of this single-track candidate downloads, as its
    /// release lists it; `None` for every other candidate. Never serialized.
    #[serde(skip)]
    pub track_file: Option<String>,
    /// The NZB an automatic grab's file-list check read; `None` for every
    /// other candidate. Never serialized.
    #[serde(skip)]
    pub nzb: Option<Bytes>,
    /// The extensions of a Soulseek album folder's audio files, as the files
    /// write them; `None` for every other candidate. Never serialized.
    #[serde(skip)]
    pub audio_extensions: Option<BTreeSet<String>>,
    /// What a grab of this release downloads. Serialized as the one flag
    /// `pack`: whether the artist pack fallback chose the release.
    #[serde(rename = "pack", default, serialize_with = "serialize_pack_flag")]
    #[schema(schema_with = pack_flag_schema)]
    pub files: GrabFiles,
    /// Whether this release's `release_id` was on the download blocklist when the
    /// search ran — a snapshot as of that search, not a live verdict, so a
    /// release blocklisted after the search still reads `false` here.
    ///
    /// The automatic acquisition path gates on it: the engine's picker skips a
    /// flagged candidate, so nothing auto-grabs a reconciler-retired release. A
    /// manual grab is not gated — there the flag is displayed, so an operator
    /// re-grabs knowingly. Nothing filters or re-sorts on it: a flagged release is
    /// still returned, still ranked in place.
    //
    // Kept inside `service` — a security gate, not a data field: `pick` auto-grabs
    // anything reading `false`, so `from_ranked` (which takes a `BlocklistSnapshot`)
    // is the only mint outside a `test-util` build. A second release source (Soulseek
    // leg) therefore cannot hand `pick` a `ReleaseView` it stamped itself.
    // Deliberately NOT a doc comment: utoipa publishes `///` verbatim into the
    // OpenAPI `description`, and this rationale is internal, not wire contract.
    // Read it via `Self::blocklisted`; serde still (de)serialises the field, so the
    // wire shape is unchanged.
    pub(super) blocklisted: bool,
}

impl ReleaseView {
    /// Whether the search that produced this view found `release_id` on the
    /// download blocklist. A snapshot as of that search, never a live check.
    #[must_use]
    pub const fn blocklisted(&self) -> bool {
        self.blocklisted
    }

    /// Whether its indexer reports no seeders for it; an unreported count is
    /// not.
    #[must_use]
    pub const fn is_unseeded(&self) -> bool {
        matches!(self.seeders, Some(0))
    }

    /// The release's link as its grab sends it:
    /// [`parse_release_url`](crate::parse_release_url)'s reading, except that the
    /// `http(s)` link of a [`ReleaseProtocol::Usenet`] release is its `.nzb`,
    /// never a `.torrent`.
    ///
    /// # Errors
    /// As [`parse_release_url`](crate::parse_release_url), for a link no grab
    /// accepts.
    pub fn release_url(&self) -> Result<ReleaseUrl, SearchServiceError> {
        release_fetch::parse_release_url(&self.download_url).map(|release_url| {
            match (release_url, self.protocol) {
                (ReleaseUrl::TorrentFile { url, content }, ReleaseProtocol::Usenet) => {
                    ReleaseUrl::NzbFile { url, content }
                }
                (release_url, _) => release_url,
            }
        })
    }

    /// Build a view with an arbitrary blocklist flag. **Test-only.**
    ///
    /// Gated behind the `test-util`
    /// feature so a production build cannot mint a view that fails open.
    #[cfg(feature = "test-util")]
    #[must_use]
    pub fn from_parts(parts: ReleaseViewParts) -> Self {
        let ReleaseViewParts {
            release_id,
            title,
            download_url,
            protocol,
            size_bytes,
            seeders,
            leechers,
            quality,
            published_at,
            categories,
            served_by,
            indexers,
            score,
            source_signals,
            expected_audio_count,
            blocklisted,
        } = parts;
        let parsed = cider_parser::parse(&title);
        Self {
            release_id,
            title,
            download_url,
            protocol,
            size_bytes,
            seeders,
            leechers,
            quality,
            published_at,
            categories,
            served_by,
            indexers,
            score,
            source_signals,
            imdb_id: None,
            source: parsed.source,
            languages: parsed.language,
            expected_audio_count,
            soulseek_match: None,
            track_file: None,
            nzb: None,
            audio_extensions: None,
            files: GrabFiles::Whole,
            blocklisted,
        }
    }

    /// The same view with `blocklisted` replaced. **Test-only.**
    ///
    /// For a fake search seam that models the real stamping — read the blocklist
    /// once, stamp every candidate it returns. Gated behind `test-util` for the
    /// same reason as [`Self::from_parts`].
    #[cfg(feature = "test-util")]
    #[must_use]
    pub fn with_blocklisted(mut self, blocklisted: bool) -> Self {
        self.blocklisted = blocklisted;
        self
    }

    pub(super) fn from_ranked(
        ranked: &RankedRelease,
        names: &HashMap<IndexerId, String>,
        blocklist: &BlocklistSnapshot,
        barred: Barred<'_>,
    ) -> Self {
        let release_id = release_id(&ranked.release);
        let blocklisted = match barred {
            Barred::AnyEntry => blocklist.contains(&release_id),
            Barred::ForATrack { folder } => {
                blocklist.bars_any_title(&release_id)
                    || folder.is_some_and(|folder| {
                        blocklist.bars_any_title(&release_id_of_url(folder.as_str()))
                    })
            }
        };
        Self {
            release_id,
            title: ranked.release.title.clone(),
            download_url: ranked.release.download_url.to_string(),
            protocol: ranked.release.protocol,
            size_bytes: ranked.release.size_bytes,
            seeders: ranked.release.seeders,
            leechers: ranked.release.leechers,
            quality: ranked.tier.unwrap_or(QualityTier::Unknown),
            published_at: ranked.release.published_at.as_second(),
            categories: ranked
                .release
                .categories
                .iter()
                .map(|category| category.newznab_code())
                .collect(),
            served_by: super::indexer_display_name(names, ranked.served_by),
            indexers: ranked
                .indexers
                .iter()
                .map(|id| super::indexer_display_name(names, *id))
                .collect(),
            score: ScoreView::from(&ranked.score),
            source_signals: ranked.release.source_signals,
            imdb_id: ranked.release.imdb_id.clone(),
            source: ranked.parsed.source,
            languages: ranked.parsed.language.clone(),
            expected_audio_count: None,
            soulseek_match: None,
            track_file: None,
            nzb: None,
            audio_extensions: None,
            files: GrabFiles::Whole,
            blocklisted,
        }
    }
}

/// What a grab of a release downloads, as far as the search that found it knows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GrabFiles {
    /// The whole release; also a release whose file list the search did not
    /// check.
    Whole,
    /// The wanted album's files of an artist pack, with their folder's
    /// non-audio files.
    Pack(FileSelection),
}

#[derive(Clone, Copy)]
pub(super) enum Barred<'folder> {
    AnyEntry,
    ForATrack { folder: Option<&'folder Url> },
}

/// Every [`ReleaseView`] field, for [`ReleaseView::from_parts`]. **Test-only.**
///
/// Gated behind `test-util`, which no production build
/// enables — outside a test the flag stays unforgeable.
#[cfg(feature = "test-util")]
pub struct ReleaseViewParts {
    /// Stable content-derived id (SHA-256 of `download_url`).
    pub release_id: String,
    /// Raw release title.
    pub title: String,
    /// Magnet, `.torrent`, `.nzb` or `slsk://` URL — the download target.
    pub download_url: String,
    /// The network the release is downloaded over.
    pub protocol: ReleaseProtocol,
    /// Total release size in bytes.
    pub size_bytes: u64,
    /// Seeder count, when the tracker reported it.
    pub seeders: Option<u32>,
    /// Leecher count, when the tracker reported it.
    pub leechers: Option<u32>,
    /// The tier the release ranked on.
    pub quality: QualityTier,
    /// Publication time, Unix seconds.
    pub published_at: i64,
    /// Newznab numeric category codes.
    pub categories: Vec<u16>,
    /// The indexer whose copy this is.
    pub served_by: String,
    /// Indexer instance names that returned this release.
    pub indexers: Vec<String>,
    /// The score breakdown against the active profile.
    pub score: ScoreView,
    /// Peer ranking signals for a Soulseek candidate, else `None`.
    pub source_signals: Option<SourceSignals>,
    /// Expected audio-file count for a Soulseek candidate, else `None`.
    pub expected_audio_count: Option<u32>,
    /// The blocklist verdict the fixture models.
    pub blocklisted: bool,
}

/// Drop every later copy of a `release_id`, then order the rest best first,
/// in the order every ranked list takes; releases that tie keep their order.
pub fn rank_releases(views: &mut Vec<ReleaseView>) {
    let mut seen = HashSet::new();
    views.retain(|view| seen.insert(view.release_id.clone()));
    views.sort_by_key(ReleaseOrder::of_view);
}

fn release_id(release: &Release) -> String {
    release_id_of_url(release.download_url.as_str())
}

// The one derivation both the search-result stamping and the grab-time expectation lookup key on, so a grab derives its key from the URL it will actually fetch rather than a client-echoed `release_id`.
pub(super) fn release_id_of_url(download_url: &str) -> String {
    hex::lower(&Sha256::digest(download_url.as_bytes()))
}

fn serialize_pack_flag<S>(files: &GrabFiles, serializer: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    serializer.serialize_bool(matches!(files, GrabFiles::Pack(_)))
}

// Built by hand because a derived property would publish the field's own doc
// comment, which says what the server holds, not what is served.
fn pack_flag_schema() -> ObjectBuilder {
    ObjectBuilder::new()
        .schema_type(Type::Boolean)
        .description(Some(PACK_FLAG_DESCRIPTION))
}

#[cfg(test)]
mod tests;
