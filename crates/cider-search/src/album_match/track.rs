//! The files of one wanted track among Soulseek search results, from whatever
//! folder holds them.

use std::time::Duration;

use cider_core::{AudioFormat, QualityTier, SlotTitle, SoulseekMatch, SourceSignals};
use cider_download::AlbumFolder;
use cider_indexers::Release;
use url::Url;

use super::version::AlbumVersions;
use super::{Credit, SourceRank, group, name, tier};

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
                && name::names_the_track(&title, &filename)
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
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::collections::BTreeSet;
    use std::time::Duration;

    use jiff::Timestamp;

    use cider_common::slsk::SlskAddress;
    use cider_core::{
        Artist, AudioAttributes, MbId, QualityTier, ReleaseProtocol, SoulseekMatch, SourceSignals,
        VARIOUS_ARTISTS_MBID,
    };
    use cider_indexers::Release;
    use url::Url;

    use super::{Credit, TrackCandidate, WantedTrack, match_track_files};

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
            added_at: Timestamp::UNIX_EPOCH,
            last_search_at: None,
            image_url: None,
            bio: None,
            bio_source_url: None,
        }
    }

    // The names alone decide: a compilation's credit asks no path to name an artist.
    fn circles() -> WantedTrack {
        WantedTrack {
            title: "Circles".to_owned(),
            album: "Kaleidoscope".to_owned(),
            artist: "Adam F".to_owned(),
            credit: various_artists(),
            length: Some(Duration::from_mins(5)),
        }
    }

    fn file_link(peer: &str, path: &str) -> Url {
        SlskAddress {
            peer: peer.to_owned(),
            path: path.to_owned(),
        }
        .file_url()
        .expect("a well-formed slsk url")
    }

    fn row(peer: &str, path: &str, length_secs: Option<u32>) -> Release {
        row_signalled(peer, path, length_secs, None)
    }

    fn row_signalled(
        peer: &str,
        path: &str,
        length_secs: Option<u32>,
        source_signals: Option<SourceSignals>,
    ) -> Release {
        Release {
            title: path.to_owned(),
            download_url: file_link(peer, path),
            protocol: ReleaseProtocol::Soulseek,
            size_bytes: 40_000_000,
            seeders: None,
            leechers: None,
            published_at: Timestamp::UNIX_EPOCH,
            categories: BTreeSet::new(),
            source_signals,
            audio: Some(AudioAttributes {
                bitrate_kbps: Some(1_000),
                bit_depth: None,
                sample_rate_hz: None,
                length_secs,
            }),
            imdb_id: None,
        }
    }

    fn matched(rows: &[Release]) -> Vec<String> {
        matched_under(rows, &[QualityTier::Flac, QualityTier::Mp3_320])
    }

    // The matched rows' paths, in the matcher's order.
    fn matched_under(rows: &[Release], ranked_tiers: &[QualityTier]) -> Vec<String> {
        match_track_files(rows, &circles(), ranked_tiers)
            .into_iter()
            .map(|candidate| {
                rows.iter()
                    .find(|row| row.download_url == candidate.download_url)
                    .map(|row| row.title.clone())
                    .expect("a candidate is one of the rows")
            })
            .collect()
    }

    fn unmeasured(title: &str, album: &str, artist: &str) -> WantedTrack {
        WantedTrack {
            title: title.to_owned(),
            album: album.to_owned(),
            artist: artist.to_owned(),
            credit: various_artists(),
            length: None,
        }
    }

    fn kept(rows: &[Release], wanted: &WantedTrack) -> Vec<String> {
        match_track_files(rows, wanted, &[QualityTier::Flac, QualityTier::Mp3_320])
            .into_iter()
            .map(|candidate| candidate.filename)
            .collect()
    }

    #[test]
    fn a_compilation_file_holding_the_title_is_a_candidate_with_its_folder_link() {
        let candidates = match_track_files(
            &[row(
                "peer",
                r"Music\Drum and Bass Warfare\CD2\05 - Adam F - Circles.flac",
                Some(301),
            )],
            &circles(),
            &[QualityTier::Flac],
        );

        assert_eq!(
            vec![TrackCandidate {
                filename: "05 - Adam F - Circles.flac".to_owned(),
                download_url: file_link(
                    "peer",
                    r"Music\Drum and Bass Warfare\CD2\05 - Adam F - Circles.flac"
                ),
                folder_url: SlskAddress {
                    peer: "peer".to_owned(),
                    path: r"Music\Drum and Bass Warfare".to_owned(),
                }
                .folder_grab_url()
                .expect("a well-formed slsk url"),
                tier: QualityTier::Flac,
                size_bytes: 40_000_000,
                source_signals: None,
                matched: SoulseekMatch::one_file(r"Music\Drum and Bass Warfare\CD2".to_owned()),
            }],
            candidates,
            "the file is a candidate, its folder link the album folder a disc folder folds into, \
             its match the disc folder that holds it",
        );
    }

    #[test]
    fn a_soulseek_file_whose_path_names_another_artist_is_not_a_candidate() {
        let rows = [
            row(
                "peer",
                r"Music\Adam Calhoun - Songs\03 - Circles.flac",
                None,
            ),
            row(
                "peer",
                r"Music\Drum and Bass Warfare\CD2\05 - Adam F - Circles.flac",
                None,
            ),
            row("peer", r"Music\Bass Classics\06 - Circles.flac", None),
        ];
        let adam_f = WantedTrack {
            credit: Credit::of(&artist("Adam F", None)),
            ..circles()
        };
        assert_eq!(
            (
                vec!["05 - Adam F - Circles.flac".to_owned()],
                vec![
                    "03 - Circles.flac".to_owned(),
                    "05 - Adam F - Circles.flac".to_owned(),
                    "06 - Circles.flac".to_owned(),
                ],
            ),
            (kept(&rows, &adam_f), {
                let mut names = kept(&rows, &circles());
                names.sort();
                names
            }),
            "a path must name the artist in whole words; a compilation's track needs none",
        );
    }

    #[test]
    fn a_soulseek_file_of_another_length_is_not_a_candidate() {
        assert_eq!(
            vec![
                r"Comp\01 Circles.flac".to_owned(),
                r"Comp\03 Circles.flac".to_owned(),
                r"Comp\04 Circles.flac".to_owned(),
            ],
            matched(&[
                row("peer", r"Comp\01 Circles.flac", Some(303)),
                row("peer", r"Comp\02 Circles.flac", Some(304)),
                row("peer", r"Comp\03 Circles.flac", Some(297)),
                row("peer", r"Comp\04 Circles.flac", None),
            ]),
            "a reported length 4 s off is refused; 3 s off and an unreported one pass",
        );
    }

    #[test]
    fn a_track_in_a_live_folder_is_not_an_item_candidate() {
        assert_eq!(
            vec![r"Music\Adam F - Kaleidoscope\05 Circles.flac".to_owned()],
            matched(&[
                row(
                    "peer",
                    r"Music\Adam F - Live at Fabric\05 Circles.flac",
                    None
                ),
                row("peer", r"Music\Fabric Live 45\05 Circles.flac", None),
                row("peer", r"Music\Adam F - Kaleidoscope\05 Circles.flac", None),
            ]),
            "a folder path naming a live recording is refused, whichever way it writes it",
        );
    }

    #[test]
    fn a_track_in_a_continuous_mix_folder_is_not_an_item_candidate() {
        assert_eq!(
            Vec::<String>::new(),
            matched(&[
                row(
                    "peer",
                    r"Balance 021 (Continuous Mix)\07 Circles.flac",
                    None
                ),
                row("peer", r"DnB Mixed by Andy C\CD1\07 Circles.flac", None),
            ]),
            "a mixed or continuous-mix folder is never a copy of the album's track",
        );
    }

    #[test]
    fn a_file_naming_another_version_is_not_a_candidate() {
        assert_eq!(
            vec![r"Comp\01 Circles.flac".to_owned()],
            matched(&[
                row("peer", r"Comp\01 Circles.flac", None),
                row("peer", r"Comp\02 Circles (Remix).flac", None),
                row("peer", r"Comp\03 Squares.flac", None),
            ]),
            "a remix and a file of another title are refused",
        );
    }

    #[test]
    fn a_remix_is_found_without_the_feat_credit_its_track_names() {
        let name = r"Hip to the Remix\11 - Seaside Suicide (Herma Puma remix).flac";

        assert_eq!(
            vec!["11 - Seaside Suicide (Herma Puma remix).flac".to_owned()],
            kept(
                &[row("peer", name, None)],
                &unmeasured(
                    "Seaside Suicide (Herma Puma remix feat. Redkin Tha Ancient & Krash Slaughta)",
                    "Hip to the Remix",
                    "Renegades of Jazz",
                ),
            ),
            "the peer's name leaves out the artists featured on the remix",
        );
    }

    #[test]
    fn a_version_word_the_wanted_titles_carry_is_no_other_version() {
        let live = WantedTrack {
            album: "Live at Brixton".to_owned(),
            ..circles()
        };
        assert_eq!(
            1,
            match_track_files(
                &[row(
                    "peer",
                    r"Adam F - Live at Brixton\05 Circles.flac",
                    None
                )],
                &live,
                &[QualityTier::Flac],
            )
            .len(),
            "the album's own word is carried",
        );
    }

    #[test]
    fn an_ogg_file_is_not_an_item_candidate() {
        assert_eq!(
            vec![r"Comp\01 Circles.flac".to_owned()],
            matched_under(
                &[
                    row("peer", r"Comp\01 Circles.flac", None),
                    row("peer", r"Comp\02 Circles.ogg", None),
                    row("peer", r"Comp\03 Circles.wav", None),
                ],
                &[QualityTier::Flac, QualityTier::Vorbis_High],
            ),
            "only FLAC, MPEG and MP4 files are candidates, so every item lands retagged",
        );
    }

    #[test]
    fn every_allowed_tier_s_copy_is_a_candidate_the_best_tier_first() {
        assert_eq!(
            vec![r"B\Circles.flac".to_owned(), r"A\Circles.mp3".to_owned()],
            matched(&[
                row("a", r"A\Circles.mp3", None),
                row("b", r"B\Circles.flac", None),
            ]),
            "an MP3 320 copy stays behind the FLAC one, so a barred FLAC copy leaves it",
        );
    }

    #[test]
    fn a_file_at_the_share_root_is_not_a_candidate() {
        assert_eq!(
            Vec::<String>::new(),
            matched(&[row("peer", "Circles.flac", None)]),
            "a file in no folder has no folder to queue it from",
        );
    }

    #[test]
    fn candidates_rank_by_their_peers_signals() {
        let slow = SourceSignals {
            free_slot: false,
            avg_speed_bps: 10,
            queue_len: 9,
        };
        let fast = SourceSignals {
            free_slot: true,
            avg_speed_bps: 900,
            queue_len: 0,
        };
        assert_eq!(
            vec![r"B\Circles.flac".to_owned(), r"A\Circles.flac".to_owned()],
            matched(&[
                row_signalled("a", r"A\Circles.flac", None, Some(slow)),
                row_signalled("b", r"B\Circles.flac", None, Some(fast)),
            ]),
            "a free slot and a short queue rank first",
        );
    }

    #[test]
    fn a_name_whose_title_is_another_song_holding_the_track_s_title_is_not_a_candidate() {
        assert_eq!(
            vec![
                "01 - Pressure.flac".to_owned(),
                "02 - Pressure.flac".to_owned(),
                "pressure.flac".to_owned(),
            ],
            kept(
                &[
                    row(
                        "a",
                        r"Music Crate (Lossless Copy)\091-adam_curtain-no_pressure_(original_mix).flac",
                        Some(400),
                    ),
                    row("b", r"{Alands}\08. Under Pressure.flac", Some(300)),
                    row(
                        "c",
                        r"Adam F\Pressure _ Rushin\01 - Pressure.flac",
                        Some(330)
                    ),
                    row("d", r"Adam F - Pressure\02 - Pressure.flac", Some(330)),
                    row("e", r"Adam F\Pressure\pressure.flac", Some(330)),
                ],
                &unmeasured("Pressure", "Pressure", "Adam F"),
            ),
            "`No Pressure` and `Under Pressure` are other songs, whatever their lengths",
        );
    }

    #[test]
    fn the_album_title_in_a_name_is_not_the_track_s_title() {
        assert_eq!(
            vec!["07 - Racing With the Sun.flac".to_owned()],
            kept(
                &[
                    row(
                        "a",
                        r"Chinese Man\Racing With the Sun\Chinese Man - Racing With the Sun - 02 - One Past.flac",
                        None,
                    ),
                    row(
                        "b",
                        r"Chinese Man\Racing With the Sun\07 - Racing With the Sun.flac",
                        None,
                    ),
                ],
                &unmeasured("Racing With the Sun", "Racing With the Sun", "Chinese Man"),
            ),
            "the title after the track number names the file's song, not the album before it",
        );
    }

    #[test]
    fn a_version_only_the_album_title_carries_is_another_version_in_a_name() {
        assert_eq!(
            vec!["02 - If You Groove.flac".to_owned()],
            kept(
                &[
                    row(
                        "a",
                        "Chinese Man - Live \u{e0} la Cigale\\02 - If You Groove (Live).flac",
                        None,
                    ),
                    row(
                        "b",
                        "Chinese Man - Live \u{e0} la Cigale\\02 - If You Groove.flac",
                        None,
                    ),
                ],
                &unmeasured("If You Groove", "Live \u{e0} la Cigale", "Chinese Man"),
            ),
            "a file name's version group must be the track title's own",
        );
    }

    #[test]
    fn the_names_of_imported_item_grabs_name_their_tracks() {
        let imported = [
            (
                "Cherrybomb",
                "Caribou - Up in Flames - 01 - Cherrybomb.flac",
            ),
            ("Mounadji \"76\"", "05. Mackjoss - Mounadji 76.flac"),
            ("Panik Attack", "02 Panik Attack.mp3"),
            (
                "Paranoid (Todd Bodine remix)",
                "03-monty_luke--paranoid_(todd_bodine_remix)-dh.mp3",
            ),
            ("la narracion grande", "01 - La Narracion Grande.flac"),
            (
                "\u{3055}\u{3089}\u{3070}80Km\u{306e}\u{9752}\u{6625}",
                "06 - \u{3055}\u{3089}\u{3070}80Km\u{306e}\u{9752}\u{6625}.flac",
            ),
            ("Here goes KAIZOKU-SEN", "07 - Here goes Kaizoku-sen.flac"),
            ("MORNING GLORY", "10 - Morning Glory.flac"),
            (
                "\u{6e56}\u{306e}\u{4e0a}50\u{30e1}\u{30fc}\u{30c8}\u{30eb}",
                "13 - \u{6e56}\u{306e}\u{4e0a}50\u{30e1}\u{30fc}\u{30c8}\u{30eb}.flac",
            ),
            (
                "Theme of Fukoyama",
                "01 - Dollkraut - Theme of Fukoyama.flac",
            ),
            ("Bright Lights", "01. Subz & Matik - Bright Lights.flac"),
            ("Glow", "03. Subz - Glow.flac"),
            ("Reach Out", "04-subz_and_matik-reach_out.mp3"),
            (
                "Kyoto Pressure",
                "05. The Green Man & Subz & Matik - Kyoto Pressure.flac",
            ),
            ("Inner Strength", "06-subz-inner_strength.mp3"),
            ("Westwind", "07-matik-westwind.mp3"),
            ("Couch Potatoe", "Subz And Matik - Couch Potatoe.Mp3"),
            ("Lighthouse Blues", "09-subz_and_matik-lighthouse_blues.mp3"),
            ("Bricktop", "10-subz_and_matik-bricktop.mp3"),
            ("Top Ranking", "12. Subz & Matik - Top Ranking.flac"),
            ("Junglesound (TC remix)", "02 - Junglesound (TC Remix).flac"),
            (
                "When the Rain Is Gone (Adam F & Cory Enemy VIP mix)",
                "06-Adam_F-When_the_Rain_is_Gone_(Adam_F_and_Cory_Enemy_VIP_Mix).mp3",
            ),
            (
                "When the Rain Is Gone (Michael Woods mix)",
                "05-Adam_F-When_the_Rain_is_Gone_(Michael_Woods_Mix).mp3",
            ),
            (
                "Stand Clear (Overseer Retake)",
                "02 - Stand Clear (Overseer Retake).mp3",
            ),
            (
                "Too Loud",
                "12 - Big Wild - Too Loud (feat. Phantogram).flac",
            ),
            ("Universe", "02. Universe (feat. iDA HAWK).flac"),
            ("80*60=98", "04 80\u{ff0a}60=98.mp3"),
            (
                "Silver Splinters",
                "Caribou - Up in Flames - 02 - Silver Splinters.flac",
            ),
            (
                "White Dwarf (Wink vocal Reinterpretation)",
                "chicken lips - white dwarf (wink vocal reinterpretation).mp3",
            ),
            (
                "Tropicalia (Blue Six original mix)",
                "02 - Blue Six - Tropicalia (Blue Six Original Mix).mp3",
            ),
            (
                "The Art of Falling Apart",
                "10 - Palace Of Pleasure - The Art Of Falling Apart.mp3",
            ),
            (
                "Pure (Mig's Petalpusher vocal)",
                "1-08 - Blue Six - Pure (Migs Petalpusher Vocal).flac",
            ),
            ("Artifact", "DJ Shadow - The Outsider - 09 - Artifact.flac"),
        ];
        for (title, name) in imported {
            assert_eq!(
                vec![name.to_owned()],
                kept(
                    &[row("peer", &format!(r"Music\Album\{name}"), None)],
                    &unmeasured(title, "Album", "Artist"),
                ),
                "{name:?} names {title:?}",
            );
        }
    }
}
