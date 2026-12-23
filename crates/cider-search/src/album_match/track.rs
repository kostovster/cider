//! The files of one wanted track among Soulseek search results, from whatever
//! folder holds them.

use std::time::Duration;

use cider_core::{AudioFormat, QualityTier, SlotTitle, SoulseekMatch, SourceSignals};
use cider_download::AlbumFolder;
use cider_indexers::Release;
use url::Url;

use super::version::AlbumVersions;
use super::{Credit, SourceRank, group, tier};

// A peer reports whole seconds, so the import's 2 s bar gets one more.
const LENGTH_TOLERANCE: Duration = Duration::from_secs(3);

// The formats an item's retag writes; a file of any other never lands on a
// track of another release.
const RETAGGABLE: [AudioFormat; 3] = [AudioFormat::Flac, AudioFormat::Mp3, AudioFormat::Mp4];

/// The track an item search looks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WantedTrack {
    pub title: String,
    pub album: String,
    pub artist: String,
    /// Whose name a Soulseek file's folder path or name must carry.
    pub credit: Credit,
    /// Its stored length, when known.
    pub length: Option<Duration>,
}

impl WantedTrack {
    /// Whether any word of `name`, a folder path or a release name, is a
    /// version word (`live`, `mix`) the track's title, its album's title and
    /// its artist all lack.
    #[must_use]
    pub fn names_another_version(&self, name: &str) -> bool {
        self.versions().names_another_anywhere(name)
    }

    fn versions(&self) -> AlbumVersions {
        AlbumVersions::of(&[self.title.clone(), self.album.clone(), self.artist.clone()])
    }

    fn length_allows(&self, reported_secs: Option<u32>) -> bool {
        match (self.length, reported_secs) {
            (Some(length), Some(secs)) => {
                Duration::from_secs(u64::from(secs)).abs_diff(length) <= LENGTH_TOLERANCE
            }
            _ => true,
        }
    }
}

/// One Soulseek file that can be the wanted track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackCandidate {
    /// The file's bare name, as the peer lists it.
    pub filename: String,
    /// The search row's own `slsk://` link to the file.
    pub download_url: Url,
    /// The `slsk://` link of the file's album folder, a disc folder folded
    /// into it, as an album candidate of that folder carries it.
    pub folder_url: Url,
    pub tier: QualityTier,
    /// The file's size, in bytes.
    pub size_bytes: u64,
    /// The peer's ranking signals, when the source reported them.
    pub source_signals: Option<SourceSignals>,
    /// The one file, in its own folder.
    pub matched: SoulseekMatch,
}

/// The files in `releases` that can be `wanted`, ranked by their tier's place
/// in `ranked_tiers`, then by source signals.
///
/// A file's name gives the track's title as the import agrees titles, setting
/// aside only decorations that name no version; its path names the wanted
/// credit and its folder no version the titles lack; it is FLAC, MPEG or MP4 of
/// a tier in `ranked_tiers`, within 3 s of the track's length where both are known.
#[must_use]
pub fn match_track_files(
    releases: &[Release],
    wanted: &WantedTrack,
    ranked_tiers: &[QualityTier],
) -> Vec<TrackCandidate> {
    let versions = wanted.versions();
    let title = SlotTitle::new(&wanted.title);
    let mut candidates: Vec<TrackCandidate> = releases
        .iter()
        .filter_map(|release| {
            let (peer, folder, filename) = group::decode(&release.download_url)?;
            let tier = tier::file_tier(&filename, release.audio.as_ref())?;
            let fits = !folder.is_empty()
                && writes_tags(&filename)
                && ranked_tiers.contains(&tier)
                && title.named_by_file_name(&filename)
                && wanted
                    .credit
                    .is_named_in([folder.as_str(), filename.as_str()])
                && !versions.names_another_anywhere(&folder)
                && wanted.length_allows(release.audio.and_then(|audio| audio.length_secs));
            if !fits {
                return None;
            }
            Some(TrackCandidate {
                folder_url: super::folder_url(&peer, AlbumFolder::of(&folder).album())?,
                filename,
                download_url: release.download_url.clone(),
                tier,
                size_bytes: release.size_bytes,
                source_signals: release.source_signals,
                matched: SoulseekMatch::one_file(folder),
            })
        })
        .collect();
    candidates.sort_by(|a, b| {
        SourceRank::of(a.tier, a.source_signals, ranked_tiers)
            .cmp(&SourceRank::of(b.tier, b.source_signals, ranked_tiers))
            .then_with(|| a.download_url.as_str().cmp(b.download_url.as_str()))
    });
    candidates
}

/// Whether `filename` names audio an item's retag writes: FLAC, MPEG or MP4.
pub fn writes_tags(filename: &str) -> bool {
    AudioFormat::of_file_name(filename).is_some_and(|format| RETAGGABLE.contains(&format))
}

#[cfg(test)]
mod tests;
