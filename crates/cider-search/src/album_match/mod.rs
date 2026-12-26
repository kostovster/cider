//! Album-candidate matcher for Soulseek search results.
//!
//! [`match_albums`] turns per-file rows into whole-folder [`AlbumCandidate`]s
//! and [`match_track_files`] into the files of one wanted track; both are pure
//! and infallible, skipping a bad row.

mod credit;
mod group;
mod pack;
mod similarity;
mod tier;
mod track;
mod version;
mod wording;

pub use credit::Credit;
pub(crate) use track::writes_tags;
pub use track::{TrackCandidate, WantedTrack, match_track_files};
pub use wording::SoulseekQuery;

use std::collections::BTreeSet;
use std::num::NonZeroU32;

use cider_common::slsk::SlskAddress;
use cider_core::{QualityTier, SoulseekMatch, SourceSignals};
use cider_download::{AlbumFolder, PeerFile};
use cider_indexers::Release;
use url::Url;

use crate::release_order::PeerRank;

// An album of this many wanted titles or fewer says too little by its titles alone: a one-word title fits any folder holding the word.
const ARTIST_NAMED_MAX_TRACKS: usize = 3;

/// The MusicBrainz-derived expectation for the album being matched.
///
/// The expected track count is `track_titles.len()`. Matching is bag-of-files:
/// title order is irrelevant, each filename is consumed at most once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpectedAlbum {
    /// The album's track titles, in any order.
    pub track_titles: Vec<String>,
}

/// One whole-folder album candidate.
///
/// Carries an explicit, file-derived [`tier`](Self::tier): a Soulseek folder
/// name has no quality tokens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbumCandidate {
    /// The Soulseek peer, case-preserved (usernames are case-sensitive).
    pub peer: String,
    /// The raw remote album folder path, verbatim (backslashes preserved).
    pub remote_dir: String,
    /// `slsk://<enc peer>/<enc remote_dir>` — folder grain.
    pub download_url: Url,
    /// The folder's quality tier (its worst audio file's tier).
    pub tier: QualityTier,
    /// The folder's audio files, the album's tracks and any extras: their
    /// count and the folders holding them, its disc folders included.
    pub matched: SoulseekMatch,
    /// The extensions of the folder's audio files, its disc folders'
    /// included, as the files write them.
    pub audio_extensions: BTreeSet<String>,
    /// The files the album's titles take, in the titles' order.
    pub taken: Vec<TakenFile>,
    /// Total size of the folder's audio files, in bytes.
    pub total_size_bytes: u64,
    /// The peer's ranking signals, when the source reported them.
    pub source_signals: Option<SourceSignals>,
}

/// The file of an album folder that takes one of the album's titles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakenFile {
    /// The title it takes.
    pub title: String,
    /// Its path from the album folder down, as a grab of the folder lands it:
    /// `Album/01 - One.flac`, or `Album/Disc 2/01 - One.flac`.
    pub path: String,
    /// The length its peer states, in whole seconds.
    pub length_secs: Option<NonZeroU32>,
}

impl TakenFile {
    // `None` for a file in no folder, whose place in the download is not known.
    fn of(title: &str, file: &group::FolderFile) -> Option<Self> {
        let remote = format!(r"{}\{}", file.folder, file.filename);
        PeerFile::of(&remote).map(|landed| Self {
            title: title.to_owned(),
            path: format!(
                "{}/{}",
                AlbumFolder::of(landed.folder()).name(),
                landed.content_file()
            ),
            length_secs: file
                .audio
                .and_then(|audio| audio.length_secs)
                .and_then(NonZeroU32::new),
        })
    }
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct SourceRank {
    rung: Option<usize>,
    // Signal-carrying peers first.
    signals: (bool, Option<PeerRank>),
}

impl SourceRank {
    fn of(tier: QualityTier, signals: Option<SourceSignals>, ranked_tiers: &[QualityTier]) -> Self {
        Self {
            // Every allowed tier stays ranked: a better tier's copies may all be barred.
            rung: ranked_tiers.iter().position(|ranked| *ranked == tier),
            signals: (signals.is_none(), signals.map(PeerRank::of)),
        }
    }
}

/// The `(peer, remote_dir)` identity of every album folder the grouping stage
/// saw, a disc folder's under its album folder.
///
/// Deterministic and permutation-invariant.
#[must_use]
pub fn seen_folders(releases: &[Release]) -> Vec<(String, String)> {
    group::group(releases).into_keys().collect()
}

/// The whole-folder album candidates in `releases` of a tier in `ranked_tiers`
/// (the profile's allowed tiers, best first), ranked by their tier's place in
/// `ranked_tiers`, then by source signals.
///
/// A folder of an album of at most three wanted titles must name `credit` in
/// its paths or file names. Deterministic and permutation-invariant; empty
/// when nothing qualified.
#[must_use]
pub fn match_albums(
    releases: &[Release],
    expected: &ExpectedAlbum,
    credit: &Credit,
    ranked_tiers: &[QualityTier],
) -> Vec<AlbumCandidate> {
    let folders = group::group(releases);

    let mut candidates: Vec<AlbumCandidate> = Vec::new();
    for ((peer, remote_dir), files) in folders {
        let Some(candidate) =
            build_candidate(peer, remote_dir, &files, expected, credit, ranked_tiers)
        else {
            continue;
        };
        candidates.push(candidate);
    }

    rank(candidates, ranked_tiers)
}

// Whole-folder atomic: a partial folder yields `None`.
fn build_candidate(
    peer: String,
    remote_dir: String,
    files: &[group::FolderFile],
    expected: &ExpectedAlbum,
    credit: &Credit,
    ranked_tiers: &[QualityTier],
) -> Option<AlbumCandidate> {
    let expected_count = expected.track_titles.len();
    if expected_count <= ARTIST_NAMED_MAX_TRACKS
        && !credit.is_named_in(
            files
                .iter()
                .flat_map(|file| [file.folder.as_str(), file.filename.as_str()]),
        )
    {
        return None;
    }
    // Two folders of one disc number would land in one local disc folder.
    if AlbumFolder::repeat_a_disc(files.iter().map(|file| file.folder.as_str())) {
        return None;
    }
    // A folder tiers as the worst file its titles take, so classify each and
    // keep the (file, tier) pairs, in an order of their own, so of two discs'
    // files of one name a title takes the same one whatever order they came in.
    let mut audio: Vec<(&group::FolderFile, QualityTier)> = files
        .iter()
        .filter_map(|file| tier::file_tier(&file.filename, file.audio.as_ref()).map(|t| (file, t)))
        .collect();
    audio.sort_by_key(|(file, _)| (&file.filename, &file.folder));

    if audio.len() < expected_count {
        return None;
    }

    let order = tier::tier_order(ranked_tiers);
    let taken = taken_audio(&audio, expected, &order)?;
    let taken_tiers: Vec<QualityTier> = taken.iter().map(|(_, tier)| *tier).collect();
    let folder_tier = tier::folder_tier(&taken_tiers, &order)?;
    if !ranked_tiers.contains(&folder_tier) {
        return None;
    }

    // The sizes are peer-reported, so a crafted folder can sum past u64::MAX: no
    // real folder does, so one that does is refused.
    let total_size_bytes = audio
        .iter()
        .try_fold(0_u64, |acc, (file, _)| acc.checked_add(file.size_bytes))?;
    let matched = SoulseekMatch::of_folders(
        u32::try_from(audio.len()).ok()?,
        audio.iter().map(|(file, _)| file.folder.clone()).collect(),
    )?;
    let audio_extensions = audio
        .iter()
        .filter_map(|(file, _)| file.filename.rsplit_once('.'))
        .map(|(_, extension)| extension.to_owned())
        .collect();
    let taken = expected
        .track_titles
        .iter()
        .zip(&taken)
        .filter_map(|(title, (file, _))| TakenFile::of(title, file))
        .collect();
    // All a folder's files share one peer/response, so its signals are any
    // file's: the first present.
    let source_signals = audio.iter().find_map(|(file, _)| file.signals);

    let download_url = folder_url(&peer, &remote_dir)?;

    Some(AlbumCandidate {
        peer,
        remote_dir,
        download_url,
        tier: folder_tier,
        matched,
        audio_extensions,
        taken,
        total_size_bytes,
        source_signals,
    })
}

// An album folder's grab URL, re-encoded: its release id is the one its grabs
// and blocklist entries carry.
fn folder_url(peer: &str, album_folder: &str) -> Option<Url> {
    SlskAddress {
        peer: peer.to_owned(),
        path: album_folder.to_owned(),
    }
    .folder_grab_url()
}

// The file each title takes, in the titles' order. The files of the tier first
// in `order` take the titles first: a lower tier's files join only while a
// title is left without a file, so a lower-tier extra never takes a title from
// the album's own file.
fn taken_audio<'file>(
    audio: &[(&'file group::FolderFile, QualityTier)],
    expected: &ExpectedAlbum,
    order: &[QualityTier],
) -> Option<Vec<(&'file group::FolderFile, QualityTier)>> {
    let mut offered: Vec<(&'file group::FolderFile, QualityTier)> = Vec::with_capacity(audio.len());
    order.iter().find_map(|rung| {
        let before = offered.len();
        offered.extend(audio.iter().filter(|(_, tier)| tier == rung));
        let names: Vec<&str> = offered
            .iter()
            .map(|(file, _)| file.filename.as_str())
            .collect();
        (before < offered.len())
            .then(|| taken_files(expected, &names))
            .flatten()
            .map(|taken| taken.iter().map(|idx| offered[*idx]).collect())
    })
}

// The index into `names` of the file each title takes, in the titles' order.
fn taken_files(expected: &ExpectedAlbum, names: &[&str]) -> Option<Vec<usize>> {
    if expected.track_titles.is_empty() {
        return None;
    }
    let versions = version::AlbumVersions::of(&expected.track_titles);
    let eligible: Vec<usize> = (0..names.len())
        .filter(|idx| !versions.names_another(names[*idx]))
        .collect();
    let eligible_names: Vec<&str> = eligible.iter().map(|idx| names[*idx]).collect();
    similarity::matching_files(&expected.track_titles, &eligible_names)
        .map(|taken| taken.into_iter().map(|idx| eligible[idx]).collect())
}

fn rank(mut candidates: Vec<AlbumCandidate>, ranked_tiers: &[QualityTier]) -> Vec<AlbumCandidate> {
    candidates.sort_by(|a, b| {
        SourceRank::of(a.tier, a.source_signals, ranked_tiers)
            .cmp(&SourceRank::of(b.tier, b.source_signals, ranked_tiers))
            .then_with(|| a.peer.cmp(&b.peer))
            .then_with(|| a.remote_dir.cmp(&b.remote_dir))
    });
    candidates
}

#[cfg(test)]
mod tests;
