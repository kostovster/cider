//! Album-candidate matcher for Soulseek search results.
//!
//! [`match_albums`] turns per-file rows into whole-folder [`AlbumCandidate`]s
//! and [`match_track_files`] into the files of one wanted track; both are pure
//! and infallible, skipping a bad row.

mod credit;
mod group;
mod name;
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

use cider_common::slsk::SlskAddress;
use cider_core::{QualityTier, SoulseekMatch, SourceSignals};
use cider_download::AlbumFolder;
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
    /// Total size of the folder's audio files, in bytes.
    pub total_size_bytes: u64,
    /// The peer's ranking signals, when the source reported them.
    pub source_signals: Option<SourceSignals>,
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
    // keep the (file, tier) pairs.
    let audio: Vec<(&group::FolderFile, QualityTier)> = files
        .iter()
        .filter_map(|file| tier::file_tier(&file.filename, file.audio.as_ref()).map(|t| (file, t)))
        .collect();

    if audio.len() < expected_count {
        return None;
    }

    let order = tier::tier_order(ranked_tiers);
    let folder_tier = tier::folder_tier(&taken_tiers(&audio, expected, &order)?, &order)?;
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
    // All a folder's files share one peer/response, so its signals are any
    // file's; take the first present in filename order to stay deterministic.
    let mut by_name: Vec<&group::FolderFile> = audio.iter().map(|(file, _)| *file).collect();
    by_name.sort_by(|a, b| a.filename.cmp(&b.filename));
    let source_signals = by_name.into_iter().find_map(|file| file.signals);

    let download_url = folder_url(&peer, &remote_dir)?;

    Some(AlbumCandidate {
        peer,
        remote_dir,
        download_url,
        tier: folder_tier,
        matched,
        audio_extensions,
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

// The files of the tier first in `order` take the titles first: a lower tier's
// files join only while a title is left without a file, so a lower-tier extra
// never takes a title from the album's own file.
fn taken_tiers(
    audio: &[(&group::FolderFile, QualityTier)],
    expected: &ExpectedAlbum,
    order: &[QualityTier],
) -> Option<Vec<QualityTier>> {
    let mut names: Vec<&str> = Vec::with_capacity(audio.len());
    let mut tiers: Vec<QualityTier> = Vec::with_capacity(audio.len());
    order.iter().find_map(|rung| {
        let before = names.len();
        let added = audio.iter().filter(|(_, tier)| tier == rung);
        names.extend(added.clone().map(|(file, _)| file.filename.as_str()));
        tiers.extend(added.map(|(_, tier)| *tier));
        (before < names.len())
            .then(|| taken_files(expected, &names))
            .flatten()
            .map(|taken| taken.iter().map(|idx| tiers[*idx]).collect())
    })
}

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
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::collections::BTreeSet;

    use jiff::Timestamp;
    use proptest::prelude::*;

    use cider_common::slsk::SlskAddress;
    use cider_core::{
        Artist, AudioAttributes, MbId, QualityTier, ReleaseProtocol, SoulseekMatch, SourceSignals,
        VARIOUS_ARTISTS_MBID,
    };
    use cider_download::WantedFiles;
    use cider_indexers::Release;

    use super::{AlbumCandidate, Credit, ExpectedAlbum, match_albums, seen_folders};
    use crate::torrent_meta::parse_torrent_meta;

    fn epoch() -> Timestamp {
        Timestamp::from_second(0).expect("epoch is valid")
    }

    fn credit(name: &str) -> Credit {
        Credit::of(&artist(name, None))
    }

    fn various_artists() -> Credit {
        Credit::of(&artist("Various Artists", Some(VARIOUS_ARTISTS_MBID)))
    }

    fn artist(name: &str, mb_id: Option<&str>) -> Artist {
        Artist {
            id: 1,
            mb_id: mb_id.map(|id| MbId::try_from(id).expect("a canonical mbid")),
            name: name.to_owned(),
            sort_name: name.to_owned(),
            country: None,
            genres: Vec::new(),
            monitored: true,
            metadata_profile_id: 1,
            quality_profile_id: 1,
            root_folder_id: 1,
            path: None,
            added_at: epoch(),
            last_search_at: None,
            image_url: None,
            bio: None,
            bio_source_url: None,
        }
    }

    // The titles alone decide: a compilation's credit asks no folder to name an artist.
    fn match_titles(
        releases: &[Release],
        expected: &ExpectedAlbum,
        ranked_tiers: &[QualityTier],
    ) -> Vec<AlbumCandidate> {
        match_albums(releases, expected, &various_artists(), ranked_tiers)
    }

    fn signals(free_slot: bool, avg_speed_bps: u32, queue_len: u32) -> SourceSignals {
        SourceSignals {
            free_slot,
            avg_speed_bps,
            queue_len,
        }
    }

    fn release(
        peer: &str,
        remote_path: &str,
        bitrate: Option<u32>,
        size: u64,
        signals: Option<SourceSignals>,
    ) -> Release {
        let download_url = SlskAddress {
            peer: peer.to_owned(),
            path: remote_path.to_owned(),
        }
        .file_url()
        .expect("well-formed slsk uri");
        let audio = bitrate.map(|kbps| AudioAttributes {
            bitrate_kbps: Some(kbps),
            bit_depth: None,
            sample_rate_hz: None,
            length_secs: None,
        });
        Release {
            title: remote_path.to_owned(),
            download_url,
            protocol: ReleaseProtocol::Soulseek,
            size_bytes: size,
            seeders: None,
            leechers: None,
            published_at: epoch(),
            categories: BTreeSet::new(),
            source_signals: signals,
            audio,
            imdb_id: None,
        }
    }

    fn expected(titles: &[&str]) -> ExpectedAlbum {
        ExpectedAlbum {
            track_titles: titles.iter().map(|t| (*t).to_owned()).collect(),
        }
    }

    const FLAC: &[&str] = &["flac"];
    const FLAC_AND_MP3: &[&str] = &["flac", "mp3"];
    const MP3_AND_OGG: &[&str] = &["mp3", "ogg"];

    fn candidate(
        remote_dir: &str,
        tier: QualityTier,
        audio_file_count: u32,
        total_size_bytes: u64,
        extensions: &[&str],
    ) -> AlbumCandidate {
        disc_candidate(
            remote_dir,
            &[remote_dir],
            tier,
            audio_file_count,
            total_size_bytes,
            extensions,
        )
    }

    fn disc_candidate(
        remote_dir: &str,
        folders: &[&str],
        tier: QualityTier,
        audio_file_count: u32,
        total_size_bytes: u64,
        extensions: &[&str],
    ) -> AlbumCandidate {
        AlbumCandidate {
            peer: "p".to_owned(),
            remote_dir: remote_dir.to_owned(),
            download_url: SlskAddress {
                peer: "p".to_owned(),
                path: remote_dir.to_owned(),
            }
            .folder_grab_url()
            .expect("well-formed slsk uri"),
            tier,
            matched: SoulseekMatch::of_folders(
                audio_file_count,
                folders.iter().map(|folder| (*folder).to_owned()).collect(),
            )
            .expect("a candidate names a folder"),
            audio_extensions: extensions
                .iter()
                .map(|extension| (*extension).to_owned())
                .collect(),
            total_size_bytes,
            source_signals: None,
        }
    }

    #[test]
    fn groups_mixed_separator_paths_into_one_folder() {
        // A folder path may mix Windows `\` and `/`; the LAST separator splits
        // folder from filename either way, so both files land in one folder.
        let releases = vec![
            release("peer", r"Music\Album/01 One.flac", None, 10, None),
            release("peer", r"Music\Album\02 Two.flac", None, 20, None),
        ];
        let got = match_titles(&releases, &expected(&["One", "Two"]), &[QualityTier::Flac]);
        assert_eq!(1, got.len());
        assert_eq!(r"Music\Album", got[0].remote_dir);
        assert_eq!(30, got[0].total_size_bytes);
    }

    #[test]
    fn separates_two_peers_and_two_folders() {
        let releases = vec![
            release("alice", r"A\01 One.flac", None, 1, None),
            release("alice", r"A\02 Two.flac", None, 1, None),
            release("bob", r"B\01 One.flac", None, 1, None),
            release("bob", r"B\02 Two.flac", None, 1, None),
        ];
        let got = match_titles(&releases, &expected(&["One", "Two"]), &[QualityTier::Flac]);
        assert_eq!(2, got.len());
        let peers: BTreeSet<&str> = got.iter().map(|c| c.peer.as_str()).collect();
        assert_eq!(BTreeSet::from(["alice", "bob"]), peers);
    }

    #[test]
    fn a_folder_whose_reported_sizes_sum_past_u64_max_is_refused() {
        let releases = vec![
            release("p", r"D\01 One.flac", None, u64::MAX, None),
            release("p", r"D\02 Two.flac", None, 1, None),
        ];
        let got = match_titles(&releases, &expected(&["One", "Two"]), &[QualityTier::Flac]);
        assert_eq!(
            Vec::<AlbumCandidate>::new(),
            got,
            "a folder whose sizes overflow is refused, not ranked at u64::MAX",
        );
    }

    #[test]
    fn exact_track_count_is_accepted() {
        let releases = vec![
            release("p", r"D\01 One.flac", None, 1, None),
            release("p", r"D\02 Two.flac", None, 1, None),
        ];
        let got = match_titles(&releases, &expected(&["One", "Two"]), &[QualityTier::Flac]);
        assert_eq!(1, got.len());
    }

    #[test]
    fn a_folder_with_a_bonus_track_is_the_album_when_every_title_matches() {
        let releases = vec![
            release("p", r"D\01 One.flac", None, 1, None),
            release("p", r"D\02 Two.flac", None, 1, None),
            release("p", r"D\03 Bonus.flac", None, 1, None),
        ];
        let got = match_titles(&releases, &expected(&["One", "Two"]), &[QualityTier::Flac]);
        assert_eq!(
            vec![candidate("D", QualityTier::Flac, 3, 3, FLAC)],
            got,
            "the folder is offered whole, its extra counted for the enqueue",
        );
    }

    #[test]
    fn an_extra_of_another_version_or_a_lower_tier_leaves_the_album_alone() {
        let releases = vec![
            release("p", r"D\01 One.flac", None, 1, None),
            release("p", r"D\02 Two.flac", None, 1, None),
            release("p", r"D\03 One (Live).flac", None, 1, None),
            release("p", r"D\04 Two (Demo).mp3", Some(320), 1, None),
        ];
        let got = match_titles(&releases, &expected(&["One", "Two"]), &[QualityTier::Flac]);
        assert_eq!(
            vec![candidate("D", QualityTier::Flac, 4, 4, FLAC_AND_MP3)],
            got,
            "only the files the album's titles take are judged for version and tier",
        );
    }

    #[test]
    fn a_live_bonus_track_does_not_refuse_a_remastered_album() {
        let releases = vec![
            release("p", r"D\01 One (Remastered).flac", None, 1, None),
            release("p", r"D\02 Two (Remastered).flac", None, 1, None),
            release("p", r"D\03 One (Live).flac", None, 1, None),
        ];
        let got = match_titles(&releases, &expected(&["One", "Two"]), &[QualityTier::Flac]);
        assert_eq!(
            vec![candidate("D", QualityTier::Flac, 3, 3, FLAC)],
            got,
            "the (Live) bonus track leaves the title One to the album's own file",
        );
    }

    #[test]
    fn an_mp3_bonus_track_does_not_refuse_a_remastered_flac_album() {
        let releases = vec![
            release("p", r"D\01 One (Remastered).flac", None, 1, None),
            release("p", r"D\02 Two (Remastered).flac", None, 1, None),
            release("p", r"D\03 One (Bonus).mp3", Some(320), 1, None),
        ];
        let got = match_titles(&releases, &expected(&["One", "Two"]), &[QualityTier::Flac]);
        assert_eq!(
            vec![candidate("D", QualityTier::Flac, 3, 3, FLAC_AND_MP3)],
            got,
            "the MP3 bonus track leaves the title One to the album's own FLAC file",
        );
    }

    #[test]
    fn a_lower_tier_bonus_track_leaves_the_folder_at_the_albums_own_tier() {
        let releases = vec![
            release("p", r"D\01 One (Remastered).flac", None, 1, None),
            release("p", r"D\02 Two (Remastered).flac", None, 1, None),
            release("p", r"D\03 One (Bonus).mp3", Some(320), 1, None),
        ];
        let got = match_titles(
            &releases,
            &expected(&["One", "Two"]),
            &[QualityTier::Flac, QualityTier::Mp3_320],
        );
        assert_eq!(
            vec![candidate("D", QualityTier::Flac, 3, 3, FLAC_AND_MP3)],
            got,
            "the album's FLAC files take its titles, so the MP3 bonus does not lower its tier",
        );
    }

    #[test]
    fn a_pack_folder_and_a_soulseek_folder_both_take_a_bonus_track_as_an_extra() {
        let names = ["01 One.flac", "02 Two.flac", "03 Bonus.flac"];
        let soulseek: Vec<Release> = names
            .iter()
            .map(|name| release("p", &format!(r"D\{name}"), None, 1, None))
            .collect();
        // The same three files under folder `D` of a pack named `Pack`.
        let pack = parse_torrent_meta(
            b"d4:infod5:filesld6:lengthi1e4:pathl1:D11:01 One.flaceed6:lengthi1e4:pathl1:D11:02 Two.flaceed6:lengthi1e4:pathl1:D13:03 Bonus.flaceee4:name4:Packee",
        )
        .expect("the pack metainfo parses");
        let album = expected(&["One", "Two"]);
        assert_eq!(
            (
                vec![candidate("D", QualityTier::Flac, 3, 3, FLAC)],
                WantedFiles::new(vec!["D/01 One.flac".to_owned(), "D/02 Two.flac".to_owned()]),
            ),
            (
                match_titles(&soulseek, &album, &[QualityTier::Flac]),
                pack.album_files(&album),
            ),
            "both folders are the album; the pack grab leaves the bonus track undownloaded",
        );
    }

    #[test]
    fn a_folder_holding_fewer_files_than_the_album_is_rejected() {
        let releases = vec![release("p", r"D\01 One.flac", None, 1, None)];
        let got = match_titles(&releases, &expected(&["One", "Two"]), &[QualityTier::Flac]);
        assert!(got.is_empty());
    }

    fn two_disc_album(first: &str, second: &str) -> Vec<Release> {
        vec![
            release(
                "p",
                &format!(r"Music\Album\{first}\01 One.flac"),
                None,
                1,
                None,
            ),
            release(
                "p",
                &format!(r"Music\Album\{first}\02 Two.flac"),
                None,
                1,
                None,
            ),
            release(
                "p",
                &format!(r"Music\Album\{second}\01 Three.flac"),
                None,
                1,
                None,
            ),
            release(
                "p",
                &format!(r"Music\Album\{second}\02 Four.flac"),
                None,
                1,
                None,
            ),
        ]
    }

    #[test]
    fn an_album_split_into_disc_folders_is_one_candidate_for_its_folder() {
        for (first, second) in [
            ("CD1", "CD2"),
            ("CD 1", "CD 2"),
            ("cd01", "cd02"),
            ("Disc 1", "Disc 2"),
            ("Disk1", "Disk2"),
            ("Disc 1 - The First", "Disc 2 - The Second"),
        ] {
            let got = match_titles(
                &two_disc_album(first, second),
                &expected(&["One", "Two", "Three", "Four"]),
                &[QualityTier::Flac],
            );
            assert_eq!(
                vec![disc_candidate(
                    r"Music\Album",
                    &[
                        &format!(r"Music\Album\{first}"),
                        &format!(r"Music\Album\{second}")
                    ],
                    QualityTier::Flac,
                    4,
                    4,
                    FLAC
                )],
                got,
                "{first}/{second}: the album folder is the candidate, every disc's files counted \
                 in the disc folders that hold them",
            );
        }
    }

    #[test]
    fn audio_beside_the_disc_folders_belongs_to_the_album() {
        let mut releases = two_disc_album("CD1", "CD2");
        releases.push(release("p", r"Music\Album\Hidden.flac", None, 1, None));
        let got = match_titles(
            &releases,
            &expected(&["One", "Two", "Three", "Four"]),
            &[QualityTier::Flac],
        );
        assert_eq!(
            vec![disc_candidate(
                r"Music\Album",
                &[r"Music\Album", r"Music\Album\CD1", r"Music\Album\CD2"],
                QualityTier::Flac,
                5,
                5,
                FLAC
            )],
            got,
            "the folder's own audio is counted with its discs' for the enqueue, the album folder \
             among the folders holding it",
        );
    }

    #[test]
    fn a_folder_names_the_extension_of_every_audio_file_it_holds_as_written() {
        let mut releases = two_disc_album("CD1", "CD2");
        releases.push(release(
            "p",
            r"Music\Album\CD2\03 Extra.MP3",
            Some(320),
            1,
            None,
        ));
        releases.push(release("p", r"Music\Album\cover.jpg", None, 1, None));
        let got = match_titles(
            &releases,
            &expected(&["One", "Two", "Three", "Four"]),
            &[QualityTier::Flac],
        );
        assert_eq!(
            vec![BTreeSet::from(["MP3".to_owned(), "flac".to_owned()])],
            got.into_iter()
                .map(|candidate| candidate.audio_extensions)
                .collect::<Vec<_>>(),
            "a disc folder's extra counts, the cover does not, and each extension keeps its case",
        );
    }

    #[test]
    fn a_disc_folder_short_of_a_title_rejects_the_whole_album() {
        let releases: Vec<Release> = two_disc_album("CD1", "CD2")
            .into_iter()
            .filter(|release| !release.title.ends_with("Four.flac"))
            .collect();
        let got = match_titles(
            &releases,
            &expected(&["One", "Two", "Three", "Four"]),
            &[QualityTier::Flac],
        );
        assert!(
            got.is_empty(),
            "no disc is taken without the other: {got:?}"
        );
    }

    #[test]
    fn two_disc_folders_of_one_number_are_not_an_album() {
        let releases = vec![
            release("p", r"Music\Album\CD1\01 One.flac", None, 1, None),
            release("p", r"Music\Album\CD1\02 Two.flac", None, 1, None),
            release("p", r"Music\Album\Disc 1\01 Three.flac", None, 1, None),
            release("p", r"Music\Album\Disc 1\02 Four.flac", None, 1, None),
        ];
        let got = match_titles(
            &releases,
            &expected(&["One", "Two", "Three", "Four"]),
            &[QualityTier::Flac],
        );
        assert!(
            got.is_empty(),
            "both would land in one local disc folder: {got:?}"
        );
    }

    #[test]
    fn a_subfolder_not_named_for_a_disc_stays_a_folder_of_its_own() {
        let releases = vec![
            release("p", r"Music\Album\01 One.flac", None, 1, None),
            release("p", r"Music\Album\02 Two.flac", None, 1, None),
            release("p", r"Music\Album\Bonus\03 Three.flac", None, 1, None),
        ];
        let got = match_titles(&releases, &expected(&["One", "Two"]), &[QualityTier::Flac]);
        assert_eq!(
            vec![candidate(r"Music\Album", QualityTier::Flac, 2, 2, FLAC)],
            got,
            "a `Bonus` folder is not a disc, so its file is not the album's",
        );
    }

    #[test]
    fn a_disc_folder_with_no_parent_folder_stays_its_own_folder() {
        let releases = vec![
            release("p", r"CD1\01 One.flac", None, 1, None),
            release("p", r"CD1\02 Two.flac", None, 1, None),
        ];
        let got = match_titles(&releases, &expected(&["One", "Two"]), &[QualityTier::Flac]);
        assert_eq!(
            vec![candidate("CD1", QualityTier::Flac, 2, 2, FLAC)],
            got,
            "a disc folder at the top of a share is an album folder of its own",
        );
    }

    #[test]
    fn seen_folders_name_the_album_folder_for_its_disc_folders() {
        assert_eq!(
            vec![("p".to_owned(), r"Music\Album".to_owned())],
            seen_folders(&two_disc_album("CD1", "CD2")),
            "a rejected disc-split album is tallied once, under its own name",
        );
    }

    #[test]
    fn non_audio_files_do_not_count_toward_the_track_gate() {
        // cover.jpg / album.nfo are dropped; the two flac files satisfy the gate.
        let releases = vec![
            release("p", r"D\01 One.flac", None, 1, None),
            release("p", r"D\02 Two.flac", None, 1, None),
            release("p", r"D\cover.jpg", None, 999, None),
            release("p", r"D\album.nfo", None, 999, None),
        ];
        let got = match_titles(&releases, &expected(&["One", "Two"]), &[QualityTier::Flac]);
        assert_eq!(1, got.len());
        assert_eq!(2, got[0].total_size_bytes, "only audio bytes are summed");
    }

    #[test]
    fn every_allowed_tier_s_folder_is_a_candidate_the_best_tier_first() {
        let fast = Some(signals(true, 9_000_000, 0));
        let slow = Some(signals(false, 1, 50));
        let releases = vec![
            release("v0peer", r"V\01 One.mp3", Some(245), 1, fast),
            release("v0peer", r"V\02 Two.mp3", Some(245), 1, fast),
            release("oggpeer", r"O\01 One.ogg", None, 1, fast),
            release("oggpeer", r"O\02 Two.ogg", None, 1, fast),
            release("mp3peer", r"M\01 One.mp3", Some(320), 1, fast),
            release("mp3peer", r"M\02 Two.mp3", Some(320), 1, fast),
            release("flacpeer", r"F\01 One.flac", None, 1, slow),
            release("flacpeer", r"F\02 Two.flac", None, 1, slow),
        ];
        let got = match_titles(
            &releases,
            &expected(&["One", "Two"]),
            &[
                QualityTier::Flac,
                QualityTier::Mp3_320,
                QualityTier::Vorbis_High,
                QualityTier::Mp3_V0,
            ],
        );
        // The order is what is asserted, so only each folder's peer and tier are
        // compared, not its remote_dir, link, file count, size or signals.
        assert_eq!(
            vec![
                ("flacpeer", QualityTier::Flac),
                ("mp3peer", QualityTier::Mp3_320),
                ("oggpeer", QualityTier::Vorbis_High),
                ("v0peer", QualityTier::Mp3_V0),
            ],
            got.iter()
                .map(|c| (c.peer.as_str(), c.tier))
                .collect::<Vec<_>>(),
            "every allowed tier's folder stays, in the profile's order before the source \
             signals, so a barred FLAC folder leaves the next tier's and MP3 V0 comes last",
        );
    }

    #[test]
    fn a_folder_of_a_format_the_import_refuses_is_skipped_for_the_next_importable_one() {
        let mut releases = Vec::new();
        for ext in ["ape", "wv", "aiff", "aif", "dsf", "dff"] {
            let peer = format!("{ext}peer");
            releases.push(release(
                &peer,
                &format!(r"{ext}\01 One.{ext}"),
                None,
                1,
                Some(signals(true, 9_000_000, 0)),
            ));
            releases.push(release(
                &peer,
                &format!(r"{ext}\02 Two.{ext}"),
                None,
                1,
                Some(signals(true, 9_000_000, 0)),
            ));
        }
        releases.push(release(
            "flacpeer",
            r"F\01 One.flac",
            None,
            1,
            Some(signals(false, 1, 50)),
        ));
        releases.push(release(
            "flacpeer",
            r"F\02 Two.flac",
            None,
            1,
            Some(signals(false, 1, 50)),
        ));
        let got = match_titles(&releases, &expected(&["One", "Two"]), &[QualityTier::Flac]);
        assert_eq!(
            vec!["flacpeer"],
            got.iter().map(|c| c.peer.as_str()).collect::<Vec<_>>(),
            "only the folder the import can land is a candidate, however well its peer answers",
        );
    }

    #[test]
    fn an_alac_folder_tiers_as_lossless() {
        let lossless = |bit_depth: Option<u32>, bitrate_kbps: Option<u32>| AudioAttributes {
            bitrate_kbps,
            bit_depth,
            sample_rate_hz: Some(44_100),
            length_secs: None,
        };
        for audio in [lossless(Some(16), None), lossless(None, Some(900))] {
            let releases: Vec<Release> = [r"A\01 One.m4a", r"A\02 Two.m4a"]
                .into_iter()
                .map(|path| Release {
                    audio: Some(audio),
                    ..release("alacpeer", path, None, 1, None)
                })
                .collect();
            let got = match_titles(
                &releases,
                &expected(&["One", "Two"]),
                &[QualityTier::Flac, QualityTier::Mp3_320],
            );
            assert_eq!(
                vec![QualityTier::Flac],
                got.iter().map(|c| c.tier).collect::<Vec<_>>(),
                "an .m4a folder carrying {audio:?} is ALAC, the FLAC tier",
            );
        }
    }

    #[test]
    fn a_folder_mixing_mp3_v0_and_vorbis_tiers_as_its_last_resort_files() {
        let mixed = [
            release("p", r"M\01 One.mp3", Some(245), 1, None),
            release("p", r"M\02 Two.ogg", None, 1, None),
        ];
        let got = match_titles(
            &mixed,
            &expected(&["One", "Two"]),
            &[
                QualityTier::Flac,
                QualityTier::Mp3_320,
                QualityTier::Vorbis_High,
                QualityTier::Mp3_V0,
            ],
        );
        assert_eq!(
            vec![candidate("M", QualityTier::Mp3_V0, 2, 2, MP3_AND_OGG)],
            got,
            "a folder is only as good as its worst file by the profile's ranking",
        );
    }

    #[test]
    fn a_folder_holding_vorbis_and_mp3_v0_sets_takes_the_vorbis_files_first() {
        let both = [
            release("p", r"M\01 One.mp3", Some(245), 1, None),
            release("p", r"M\02 Two.mp3", Some(245), 1, None),
            release("p", r"M\01 One.ogg", None, 1, None),
            release("p", r"M\02 Two.ogg", None, 1, None),
        ];
        let got = match_titles(
            &both,
            &expected(&["One", "Two"]),
            &[
                QualityTier::Flac,
                QualityTier::Mp3_320,
                QualityTier::Vorbis_High,
                QualityTier::Mp3_V0,
            ],
        );
        assert_eq!(
            vec![candidate("M", QualityTier::Vorbis_High, 4, 4, MP3_AND_OGG)],
            got,
            "the profile ranks Vorbis above its last resort, so the Vorbis set takes the titles",
        );
    }

    #[test]
    fn mp3_320_and_mp3_v0_split_by_bitrate() {
        let at_320 = vec![
            release("p", r"M\01 One.mp3", Some(320), 1, None),
            release("p", r"M\02 Two.mp3", Some(320), 1, None),
        ];
        let got = match_titles(&at_320, &expected(&["One", "Two"]), &[QualityTier::Mp3_320]);
        assert_eq!(1, got.len());
        assert_eq!(QualityTier::Mp3_320, got[0].tier);

        let below_320 = vec![
            release("p", r"M\01 One.mp3", Some(256), 1, None),
            release("p", r"M\02 Two.mp3", None, 1, None),
        ];
        let got = match_titles(
            &below_320,
            &expected(&["One", "Two"]),
            &[QualityTier::Mp3_V0],
        );
        assert_eq!(1, got.len());
        assert_eq!(QualityTier::Mp3_V0, got[0].tier);
    }

    #[test]
    fn folder_tier_is_the_worst_file() {
        // A mostly-FLAC folder with one MP3 tiers as MP3 (its worst file), so it
        // is rejected under a FLAC-only allow-list and accepted under MP3.
        let releases = vec![
            release("p", r"D\01 One.flac", None, 1, None),
            release("p", r"D\02 Two.mp3", Some(320), 1, None),
        ];
        let flac_only = match_titles(&releases, &expected(&["One", "Two"]), &[QualityTier::Flac]);
        assert!(flac_only.is_empty(), "worst file (mp3) fails a flac allow");
        let mp3_ok = match_titles(
            &releases,
            &expected(&["One", "Two"]),
            &[QualityTier::Mp3_320],
        );
        assert_eq!(1, mp3_ok.len());
        assert_eq!(QualityTier::Mp3_320, mp3_ok[0].tier);
    }

    #[test]
    fn tier_absent_from_allow_list_is_rejected() {
        let releases = vec![
            release("p", r"D\01 One.flac", None, 1, None),
            release("p", r"D\02 Two.flac", None, 1, None),
        ];
        let got = match_titles(
            &releases,
            &expected(&["One", "Two"]),
            &[QualityTier::Mp3_320],
        );
        assert!(got.is_empty());
    }

    #[test]
    fn track_number_prefixes_and_junk_still_match() {
        // Leading track numbers, underscores and separators are normalised away.
        let releases = vec![
            release("p", r"D\01_-_Hello_World.flac", None, 1, None),
            release("p", r"D\02. Goodbye (Blue) Sky.flac", None, 1, None),
        ];
        let got = match_titles(
            &releases,
            &expected(&["Hello World", "Goodbye Blue Sky"]),
            &[QualityTier::Flac],
        );
        assert_eq!(1, got.len());
    }

    #[test]
    fn reordered_filenames_still_match_bag_of_files() {
        // Filenames in a different order than the tracklist still match.
        let releases = vec![
            release("p", r"D\02 Second Song.flac", None, 1, None),
            release("p", r"D\01 First Song.flac", None, 1, None),
        ];
        let got = match_titles(
            &releases,
            &expected(&["First Song", "Second Song"]),
            &[QualityTier::Flac],
        );
        assert_eq!(1, got.len());
    }

    #[test]
    fn wrong_edition_below_threshold_rejects_the_whole_folder() {
        // One title far below threshold rejects the folder whole — prior art's
        // wrong-edition failure mode.
        let releases = vec![
            release("p", r"D\01 Hello World.flac", None, 1, None),
            release(
                "p",
                r"D\02 Totally Different Track Name.flac",
                None,
                1,
                None,
            ),
        ];
        let got = match_titles(
            &releases,
            &expected(&["Hello World", "Goodbye Blue Sky"]),
            &[QualityTier::Flac],
        );
        assert!(got.is_empty());
    }

    #[test]
    fn another_volume_of_a_one_song_album_is_no_candidate() {
        let releases = vec![release(
            "p",
            "Music\\Nightmares on Wax - The EXP Tapes 86-97 Volume 7\\01 The EXP Tapes \
             86\u{2013}97 Volume 7.flac",
            None,
            1,
            None,
        )];
        assert_eq!(
            Vec::<AlbumCandidate>::new(),
            match_albums(
                &releases,
                &expected(&["The EXP Tapes 86\u{2013}97: Volume 8"]),
                &credit("Nightmares on Wax"),
                &[QualityTier::Flac],
            ),
            "volume 7's folder is not volume 8",
        );
    }

    fn named_folders(credited: &Credit, titles: &[&str], paths: &[&str]) -> Vec<String> {
        let releases: Vec<Release> = paths
            .iter()
            .map(|path| release("p", path, None, 1, None))
            .collect();
        match_albums(&releases, &expected(titles), credited, &[QualityTier::Flac])
            .into_iter()
            .map(|candidate| candidate.remote_dir)
            .collect()
    }

    #[test]
    fn a_one_song_folder_of_another_artist_is_refused() {
        assert_eq!(
            (Vec::<String>::new(), Vec::<String>::new()),
            (
                named_folders(
                    &credit("K/DA"),
                    &["MORE"],
                    &[r"Music\Dave Neven - Love You More\01 - Love You More.flac"],
                ),
                named_folders(
                    &credit("Adam F"),
                    &["Pressure"],
                    &[r"Music\Adam Calhoun - Pressure\01 Pressure.flac"],
                ),
            ),
            "a title the folder holds says nothing of whose record it is",
        );
    }

    #[test]
    fn a_small_album_folder_naming_its_artist_in_soulseek_spelling_is_the_album() {
        assert_eq!(
            (
                vec![r"Music\KDA - MORE (2020)".to_owned()],
                vec![r"Music\Kraak and Smaak - Chrome Waves".to_owned()],
                vec![r"Music\Trentemoller - X".to_owned()],
            ),
            (
                named_folders(
                    &credit("K/DA"),
                    &["MORE"],
                    &[r"Music\KDA - MORE (2020)\01 MORE.flac"],
                ),
                named_folders(
                    &credit("Kraak & Smaak"),
                    &["Chrome Waves", "Squeeze Me"],
                    &[
                        r"Music\Kraak and Smaak - Chrome Waves\01 Chrome Waves.flac",
                        r"Music\Kraak and Smaak - Chrome Waves\02 Squeeze Me.flac",
                    ],
                ),
                named_folders(
                    &credit("Trentem\u{f8}ller"),
                    &["X"],
                    &[r"Music\Trentemoller - X\01 X.flac"],
                ),
            ),
            "the artist reads as the search text reads it: its words joined, `&` and `and` \
             left out, accents folded",
        );
    }

    #[test]
    fn a_four_song_or_various_artists_folder_needs_no_artist_name() {
        assert_eq!(
            (vec!["D".to_owned()], vec!["D".to_owned()]),
            (
                named_folders(
                    &credit("Someone"),
                    &["One", "Two", "Three", "Four"],
                    &[
                        r"D\01 One.flac",
                        r"D\02 Two.flac",
                        r"D\03 Three.flac",
                        r"D\04 Four.flac",
                    ],
                ),
                named_folders(&various_artists(), &["One"], &[r"D\01 One.flac"]),
            ),
            "four titles say enough, and a compilation names no one artist",
        );
    }

    fn decorated_folder(decoration: &str) -> Vec<Release> {
        vec![
            release("p", &format!(r"D\01 One {decoration}.flac"), None, 1, None),
            release("p", &format!(r"D\02 Two {decoration}.flac"), None, 1, None),
        ]
    }

    #[test]
    fn a_folder_of_another_version_is_not_the_album() {
        let decorations = [
            "(Extended Mix)",
            "(Instrumental)",
            "[Live]",
            "(Radio Edit) [FLAC]",
            "(Live) (2011 Remaster) [FLAC]",
            "(Piano Version)",
        ];
        for decoration in decorations {
            let got = match_titles(
                &decorated_folder(decoration),
                &expected(&["One", "Two"]),
                &[QualityTier::Flac],
            );
            assert!(
                got.is_empty(),
                "a folder of {decoration:?} files is another version of the plain album",
            );
        }
    }

    #[test]
    fn a_version_the_albums_own_titles_carry_is_the_album() {
        let cases: [([&str; 2], [&str; 2]); 4] = [
            (
                ["One (Instrumental)", "Two (Instrumental)"],
                [
                    r"D\01 One (Instrumental).flac",
                    r"D\02 Two (Instrumental).flac",
                ],
            ),
            (
                ["One", "Two (Live)"],
                [r"D\01 One.flac", r"D\02 Two (Live).flac"],
            ),
            (
                ["Uno", "Canci\u{f3}n (Versi\u{f3}n Ac\u{fa}stica)"],
                [
                    r"D\01 Uno.flac",
                    "D\\02 Canci\u{f3}n (Versi\u{f3}n Ac\u{fa}stica).flac",
                ],
            ),
            (
                ["One - Extended Mix", "Two"],
                [r"D\01 One (Extended Mix).flac", r"D\02 Two.flac"],
            ),
        ];
        for (titles, files) in cases {
            let releases: Vec<Release> = files
                .iter()
                .map(|path| release("p", path, None, 1, None))
                .collect();
            let got = match_titles(&releases, &expected(&titles), &[QualityTier::Flac]);
            assert_eq!(
                1,
                got.len(),
                "{files:?} carry only the versions the titles {titles:?} carry",
            );
        }
    }

    #[test]
    fn a_decoration_leaving_the_recording_alone_is_still_the_album() {
        let decorations = [
            "(2011 Remaster)",
            "[Bonus Track]",
            "(120321_01)",
            "(feat. Live Crew)",
            "(Original Mix)",
        ];
        for decoration in decorations {
            let got = match_titles(
                &decorated_folder(decoration),
                &expected(&["One", "Two"]),
                &[QualityTier::Flac],
            );
            assert_eq!(
                1,
                got.len(),
                "{decoration:?} leaves the recording alone, so the folder is the album",
            );
        }
    }

    #[test]
    fn a_group_holding_no_version_word_the_titles_lack_is_still_the_album() {
        let cases: [([&str; 2], [&str; 2]); 4] = [
            (
                ["Adagio", "Fratres"],
                [
                    "D\\01 Adagio (Arvo P\u{e4}rt).flac",
                    "D\\02 Fratres (Arvo P\u{e4}rt).flac",
                ],
            ),
            (
                ["One", "Two"],
                ["D\\01 One [Bj\u{f6}rk].flac", r"D\02 Two.flac"],
            ),
            (
                ["Uno", "Canci\u{f3}n"],
                [
                    r"D\01 Uno.flac",
                    "D\\02 Canci\u{f3}n (Versi\u{f3}n Ac\u{fa}stica).flac",
                ],
            ),
            (
                [
                    "One (live at Wembley Stadium, 1986)",
                    "Two (live at Wembley Stadium, 1986)",
                ],
                [
                    r"D\01 One (Live at Wembley, 1986).flac",
                    r"D\02 Two (Live at Wembley, 1986).flac",
                ],
            ),
        ];
        for (titles, files) in cases {
            let releases: Vec<Release> = files
                .iter()
                .map(|path| release("p", path, None, 1, None))
                .collect();
            let got = match_titles(&releases, &expected(&titles), &[QualityTier::Flac]);
            assert_eq!(
                1,
                got.len(),
                "every version word in {files:?} is one the titles {titles:?} carry; \
                 words only their non-ASCII letters could mark are left to the import",
            );
        }
    }

    #[test]
    fn a_performer_credit_is_still_the_album() {
        let decorations = [
            "(London Symphony Orchestra)",
            "(Glenn Gould, piano)",
            "(Lead Vocals: Ann Wilson)",
        ];
        for decoration in decorations {
            let got = match_titles(
                &decorated_folder(decoration),
                &expected(&["One", "Two"]),
                &[QualityTier::Flac],
            );
            assert_eq!(
                1,
                got.len(),
                "{decoration:?} credits a performer, which a tag title does not carry",
            );
        }
    }

    #[test]
    fn a_version_group_behind_three_others_is_left_to_the_import() {
        let got = match_titles(
            &decorated_folder("(Live) (2011) (Remaster) [FLAC]"),
            &expected(&["One", "Two"]),
            &[QualityTier::Flac],
        );
        assert_eq!(
            1,
            got.len(),
            "the gate reads three trailing groups, so a fourth-from-last (Live) is the import's to refuse",
        );
    }

    #[test]
    fn ranks_by_free_slot_then_queue_then_speed() {
        let releases = vec![
            // free slot false, would rank last of the three.
            release(
                "no_slot",
                r"A\01 One.flac",
                None,
                1,
                Some(signals(false, 9000, 0)),
            ),
            release(
                "no_slot",
                r"A\02 Two.flac",
                None,
                1,
                Some(signals(false, 9000, 0)),
            ),
            // free slot, queue 5.
            release(
                "slow_q",
                r"B\01 One.flac",
                None,
                1,
                Some(signals(true, 9000, 5)),
            ),
            release(
                "slow_q",
                r"B\02 Two.flac",
                None,
                1,
                Some(signals(true, 9000, 5)),
            ),
            // free slot, queue 0, fast — the winner.
            release(
                "best",
                r"C\01 One.flac",
                None,
                1,
                Some(signals(true, 9000, 0)),
            ),
            release(
                "best",
                r"C\02 Two.flac",
                None,
                1,
                Some(signals(true, 9000, 0)),
            ),
        ];
        let got = match_titles(&releases, &expected(&["One", "Two"]), &[QualityTier::Flac]);
        let order: Vec<&str> = got.iter().map(|c| c.peer.as_str()).collect();
        assert_eq!(vec!["best", "slow_q", "no_slot"], order);
    }

    #[test]
    fn speed_breaks_ties_after_free_slot_and_queue() {
        let releases = vec![
            release(
                "slow",
                r"A\01 One.flac",
                None,
                1,
                Some(signals(true, 1000, 0)),
            ),
            release(
                "slow",
                r"A\02 Two.flac",
                None,
                1,
                Some(signals(true, 1000, 0)),
            ),
            release(
                "fast",
                r"B\01 One.flac",
                None,
                1,
                Some(signals(true, 9000, 0)),
            ),
            release(
                "fast",
                r"B\02 Two.flac",
                None,
                1,
                Some(signals(true, 9000, 0)),
            ),
        ];
        let got = match_titles(&releases, &expected(&["One", "Two"]), &[QualityTier::Flac]);
        let order: Vec<&str> = got.iter().map(|c| c.peer.as_str()).collect();
        assert_eq!(vec!["fast", "slow"], order);
    }

    #[test]
    fn exact_signal_ties_break_by_peer_then_remote_dir() {
        let sig = Some(signals(true, 5000, 0));
        let releases = vec![
            release("zeta", r"Z\01 One.flac", None, 1, sig),
            release("zeta", r"Z\02 Two.flac", None, 1, sig),
            release("alpha", r"A\01 One.flac", None, 1, sig),
            release("alpha", r"A\02 Two.flac", None, 1, sig),
        ];
        let got = match_titles(&releases, &expected(&["One", "Two"]), &[QualityTier::Flac]);
        let order: Vec<&str> = got.iter().map(|c| c.peer.as_str()).collect();
        assert_eq!(vec!["alpha", "zeta"], order);
    }

    #[test]
    fn folder_url_round_trips_through_the_441_decoder() {
        // The emitted folder URL must decode:
        // strip `slsk://`, split_once('/'), percent-decode each half.
        let releases = vec![
            release("Case_Peer", r"@@x\My Album\01 One.flac", None, 1, None),
            release("Case_Peer", r"@@x\My Album\02 Two.flac", None, 1, None),
        ];
        let got = match_titles(&releases, &expected(&["One", "Two"]), &[QualityTier::Flac]);
        assert_eq!(1, got.len());
        let serialized = got[0].download_url.as_str();
        let rest = serialized.strip_prefix("slsk://").expect("slsk prefix");
        let (peer_enc, dir_enc) = rest.split_once('/').expect("peer/dir split");
        assert_eq!("Case_Peer", pct_decode(peer_enc));
        assert_eq!(r"@@x\My Album", pct_decode(dir_enc));
    }

    // A folder's release id, which its grabs and blocklist rows carry, hashes
    // these bytes.
    #[test]
    fn a_folder_link_spells_its_peer_and_folder_as_recorded() {
        let links: Vec<Option<String>> = [
            ("Peer", "Album"),
            ("MixedCase", "Album/"),
            ("a/b", r"Music\Album\"),
            ("ev/il?x#y", r"Music\.."),
            ("Ünï", "a.b"),
            ("Peer", "Déjà Vu"),
            ("Peer", ".."),
            ("x.y", "Album"),
        ]
        .into_iter()
        .map(|(peer, dir)| super::folder_url(peer, dir).map(|url| url.as_str().to_owned()))
        .collect();
        assert_eq!(
            vec![
                Some("slsk://Peer/Album".to_owned()),
                Some("slsk://MixedCase/Album%2F".to_owned()),
                Some("slsk://a%2Fb/Music%5CAlbum%5C".to_owned()),
                Some("slsk://ev%2Fil%3Fx%23y/Music%5C..".to_owned()),
                Some("slsk://%C3%9Cn%C3%AF/a.b".to_owned()),
                Some("slsk://Peer/D%C3%A9j%C3%A0%20Vu".to_owned()),
                Some("slsk://Peer/".to_owned()),
                Some("slsk://x.y/Album".to_owned()),
            ],
            links,
        );
    }

    fn pct_decode(encoded: &str) -> String {
        let bytes = encoded.as_bytes();
        let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' && i + 2 < bytes.len() {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).expect("hex ascii");
                out.push(u8::from_str_radix(hex, 16).expect("valid hex"));
                i += 3;
            } else {
                out.push(bytes[i]);
                i += 1;
            }
        }
        String::from_utf8(out).expect("utf-8")
    }

    #[derive(Debug, Clone)]
    struct GenFile {
        peer: u8,
        folder: u8,
        stem: String,
        ext: &'static str,
        bitrate: Option<u32>,
        free_slot: bool,
        speed: u32,
        queue: u32,
    }

    fn gen_file() -> impl Strategy<Value = GenFile> {
        (
            0u8..3,
            0u8..3,
            "[a-z ]{1,8}",
            prop::sample::select(vec!["flac", "mp3", "ogg", "jpg", "nfo"]),
            prop::option::of(200u32..1000),
            any::<bool>(),
            0u32..10_000,
            0u32..10,
        )
            .prop_map(
                |(peer, folder, stem, ext, bitrate, free_slot, speed, queue)| GenFile {
                    peer,
                    folder,
                    stem,
                    ext,
                    bitrate,
                    free_slot,
                    speed,
                    queue,
                },
            )
    }

    fn build_releases(files: &[GenFile]) -> Vec<Release> {
        files
            .iter()
            .enumerate()
            .map(|(i, f)| {
                let path = format!(
                    r"peer{}\album{}\{:02} {}.{}",
                    f.peer, f.folder, i, f.stem, f.ext
                );
                release(
                    &format!("peer{}", f.peer),
                    &path,
                    f.bitrate,
                    1,
                    Some(signals(f.free_slot, f.speed, f.queue)),
                )
            })
            .collect()
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(96))]

        // ATOMICITY: every emitted folder holds at least the album's tracks — a
        // partial folder is never emitted — and the candidate counts all of it.
        #[test]
        fn emitted_candidates_always_hold_the_expected_count(
            files in prop::collection::vec(gen_file(), 0..12),
            titles in prop::collection::vec("[a-z ]{1,8}", 0..5),
        ) {
            let releases = build_releases(&files);
            let exp = ExpectedAlbum { track_titles: titles };
            let allowed = [
                QualityTier::Flac,
                QualityTier::Mp3_320,
                QualityTier::Mp3_V0,
                QualityTier::Vorbis_High,
            ];
            let got = match_titles(&releases, &exp, &allowed);
            for candidate in &got {
                // Re-derive the emitted folder's audio-file count straight from the
                // input GenFiles — asserting the REAL invariant (the folder truly
                // holds at least `expected` audio files, no partial folder is ever
                // emitted), not the candidate's own field assignment.
                let audio_in_folder = files
                    .iter()
                    .filter(|f| {
                        format!("peer{}", f.peer) == candidate.peer
                            && format!(r"peer{}\album{}", f.peer, f.folder) == candidate.remote_dir
                            && matches!(f.ext, "flac" | "mp3" | "ogg")
                    })
                    .count();
                prop_assert!(exp.track_titles.len() <= audio_in_folder);
                prop_assert_eq!(usize::try_from(candidate.matched.audio_files()).expect("a folder count fits usize"), audio_in_folder);
            }
        }

        #[test]
        fn output_is_deterministic_and_permutation_invariant(
            files in prop::collection::vec(gen_file(), 0..12),
            titles in prop::collection::vec("[a-z ]{1,8}", 0..5),
            keys in prop::collection::vec(any::<u64>(), 0..12),
        ) {
            let releases = build_releases(&files);
            let exp = ExpectedAlbum { track_titles: titles };
            let allowed = [
                QualityTier::Flac,
                QualityTier::Mp3_320,
                QualityTier::Mp3_V0,
                QualityTier::Vorbis_High,
            ];

            let once = match_titles(&releases, &exp, &allowed);
            let twice = match_titles(&releases, &exp, &allowed);
            prop_assert_eq!(&once, &twice);

            let mut idx: Vec<usize> = (0..releases.len()).collect();
            idx.sort_by_key(|&i| keys.get(i).copied().unwrap_or(0));
            let shuffled: Vec<Release> = idx.into_iter().map(|i| releases[i].clone()).collect();
            let permuted = match_titles(&shuffled, &exp, &allowed);
            prop_assert_eq!(&once, &permuted);
        }
    }

    // A direct (non-proptest) permutation check on a hand-built corpus, so the invariant is pinned even if the generator space shifts.
    #[test]
    fn reversing_input_does_not_change_output() {
        let mut releases = vec![
            release("b", r"B\01 One.flac", None, 1, Some(signals(true, 100, 0))),
            release("b", r"B\02 Two.flac", None, 1, Some(signals(true, 100, 0))),
            release(
                "a",
                r"A\01 One.mp3",
                Some(320),
                1,
                Some(signals(false, 50, 2)),
            ),
            release(
                "a",
                r"A\02 Two.mp3",
                Some(320),
                1,
                Some(signals(false, 50, 2)),
            ),
        ];
        let exp = expected(&["One", "Two"]);
        let allowed = [QualityTier::Flac, QualityTier::Mp3_320];
        let forward = match_titles(&releases, &exp, &allowed);
        releases.reverse();
        let backward = match_titles(&releases, &exp, &allowed);
        assert_eq!(forward, backward);
    }
}
