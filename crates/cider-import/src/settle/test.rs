#![allow(clippy::expect_used)]
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use cider_core::{
    AudioAttributes, MbId, MediaType, ProfileLanguage, QualityProfile, QualityTier, Resolution,
};
use cider_test_support::media_files::{FILM_MKV, FILM_MP4};
use lofty::file::{AudioFile as _, FileType, TaggedFileExt as _};

use crate::naming;

use super::{
    Claim, Heard, Judged, Judgement, NamedTier, SlotCopy, Winner, effective_tier, judge,
    media_length, named_tier, states_a_length, winner_of,
};

const VOCAL: &str = "0f6a5e3c-1d2b-4c5d-8e9f-0a1b2c3d4e5f";
const INSTRUMENTAL: &str = "1a2b3c4d-5e6f-4a1b-9c2d-3e4f5a6b7c8d";
const AVI_HEADER: [u8; 16] = *b"RIFF\x08\0\0\0AVI LIST";
const EBML_HEADER: [u8; 4] = [0x1a, 0x45, 0xdf, 0xa3];

#[test]
fn audio_lengths_agree_within_three_seconds() {
    for (gap_ms, expected) in [
        (0, Judgement::Redundant),
        (2_900, Judgement::Redundant),
        (3_000, Judgement::Redundant),
        (3_100, Judgement::Distinct),
    ] {
        let held = track("01 - Song.flac", QualityTier::Flac, 200_000);
        let copy = track("copy/01 - Song.flac", QualityTier::Flac, 200_000 + gap_ms);
        assert_eq!(
            vec![expected],
            verdicts(Some(&held), vec![copy], &music()),
            "{gap_ms} ms"
        );
    }
}

#[test]
fn video_lengths_agree_within_one_percent_of_the_winners_length() {
    for (gap_ms, expected) in [
        (9_900, Judgement::Redundant),
        (10_000, Judgement::Redundant),
        (10_100, Judgement::Distinct),
    ] {
        let held = movie(
            "Heat (1995) WEBDL-1080p.mkv",
            QualityTier::WebDl1080p,
            1_000_000,
        );
        let copy = movie(
            "Heat.1995.1080p.WEB-DL.mkv",
            QualityTier::WebDl1080p,
            1_000_000 - gap_ms,
        );
        assert_eq!(
            vec![expected],
            verdicts(Some(&held), vec![copy], &video()),
            "{gap_ms} ms"
        );
    }
}

#[test]
fn an_unknown_length_is_never_the_same_content() {
    let known = track("01 - Song.flac", QualityTier::Flac, 200_000);
    let unknown = SlotCopy {
        length: None,
        ..track("copy/01 - Song.flac", QualityTier::Flac, 0)
    };
    assert_eq!(
        vec![Judgement::Distinct],
        verdicts(Some(&known), vec![unknown.clone()], &music())
    );
    assert_eq!(
        vec![Judgement::Distinct],
        verdicts(Some(&unknown), vec![known], &music())
    );
}

#[test]
fn identical_audio_is_one_content_whatever_the_claims_and_recordings() {
    let held = SlotCopy {
        recording: Some(mbid(VOCAL)),
        ..track("02 - Live at 2:37.flac", QualityTier::Flac, 375_107)
    };
    let unmeasured = SlotCopy {
        path: PathBuf::from("/music/Peshay/Miles From Home/02 - Live at 2-37.flac"),
        recording: Some(mbid(INSTRUMENTAL)),
        claim: Claim::Loose,
        ..held.clone()
    };
    let measured = SlotCopy {
        heard: BTreeMap::from([(held.path.clone(), Heard::Payload)]),
        ..unmeasured.clone()
    };
    let unranked = SlotCopy {
        tier: QualityTier::Unknown,
        ..measured.clone()
    };
    assert_eq!(
        vec![
            Judgement::Distinct,
            Judgement::Redundant,
            Judgement::Distinct
        ],
        verdicts(Some(&held), vec![unmeasured, measured, unranked], &music()),
        "a loose copy of another recording id holds the held file's content once its audio \
             is measured the same, never with a tier the profile does not rank",
    );
}

#[test]
fn copies_heard_alike_are_one_content_within_the_length_bar_whatever_their_claims() {
    let held = SlotCopy {
        claim: Claim::Loose,
        ..track("01 - Smash & Grab.mp3", QualityTier::Mp3_320, 254_000)
    };
    let alike = |length_ms| SlotCopy {
        claim: Claim::Loose,
        heard: BTreeMap::from([(held.path.clone(), Heard::Alike)]),
        ..track(
            "copy/01 - Smash & Grab.mp3",
            QualityTier::Mp3_320,
            length_ms,
        )
    };
    assert_eq!(
        vec![Judgement::Redundant, Judgement::Distinct],
        verdicts(Some(&held), vec![alike(252_000), alike(250_000)], &music()),
        "loose copies heard alike are one content within 3 s, never past it",
    );
}

#[test]
fn a_copy_holding_the_held_files_audio_replaces_it_only_when_it_names_the_slot() {
    let held = track("03 Moving With You.mp3", QualityTier::Mp3_320, 270_000);
    let holding = SlotCopy {
        heard: BTreeMap::from([(held.path.clone(), Heard::Holds)]),
        ..track("copy/03 Moving With You.mp3", QualityTier::Mp3_320, 314_000)
    };
    let at_its_length = SlotCopy {
        at_slot_length: true,
        ..holding.clone()
    };
    let by_its_recording = SlotCopy {
        claim: Claim::RecordingId,
        ..holding.clone()
    };
    let worse = SlotCopy {
        tier: QualityTier::Mp3_V0,
        ..at_its_length.clone()
    };
    assert_eq!(
        [
            vec![Judgement::Replaces],
            vec![Judgement::Replaces],
            vec![Judgement::Distinct],
            vec![Judgement::Distinct],
        ],
        [
            verdicts(Some(&held), vec![at_its_length], &music()),
            verdicts(Some(&held), vec![by_its_recording], &music()),
            verdicts(Some(&held), vec![holding], &music()),
            verdicts(Some(&held), vec![worse], &music()),
        ],
        "a copy holding the held file replaces it at the slot's length or recording, ranking \
             equal or better; otherwise both stay",
    );
}

#[test]
fn a_copy_inside_the_held_file_goes_only_when_the_held_file_names_the_slot() {
    let held = track("04 - Work.mp3", QualityTier::Mp3_320, 263_000);
    let inside = SlotCopy {
        heard: BTreeMap::from([(held.path.clone(), Heard::HeldIn)]),
        ..track("copy/01-04 - Work.mp3", QualityTier::Mp3_320, 252_000)
    };
    let held_at_its_length = SlotCopy {
        at_slot_length: true,
        ..held.clone()
    };
    assert_eq!(
        (vec![Judgement::Redundant], vec![Judgement::Distinct]),
        (
            verdicts(Some(&held_at_its_length), vec![inside.clone()], &music()),
            verdicts(Some(&held), vec![inside], &music()),
        ),
        "the copy inside goes only while the held file is at its track's length",
    );
}

#[test]
fn an_image_holding_a_claims_audio_never_wins_by_it() {
    let image = SlotCopy {
        claim: Claim::RecordingId,
        recording: Some(mbid(VOCAL)),
        image_of_slot: true,
        ..track("Side A.flac", QualityTier::Flac, 600_000)
    };
    let claim = SlotCopy {
        claim: Claim::Loose,
        at_slot_length: true,
        heard: BTreeMap::from([(image.path.clone(), Heard::HeldIn)]),
        ..track("04 - Song.flac", QualityTier::Flac, 240_000)
    };
    assert_eq!(
        (vec![Judgement::Distinct], vec![Judgement::Distinct]),
        (
            verdicts(Some(&image), vec![claim.clone()], &music()),
            verdicts(None, vec![image.clone(), claim], &music())
                .into_iter()
                .skip(1)
                .collect(),
        ),
        "a 10-minute image of the track's recording holding a loose claim's 4-minute \
             audio deletes nothing",
    );
}

#[test]
fn a_fingerprint_never_joins_two_recording_ids() {
    let held = SlotCopy {
        recording: Some(mbid(VOCAL)),
        at_slot_length: true,
        ..track("05 - Warm & Easy.mp3", QualityTier::Mp3_320, 183_000)
    };
    let heard = |heard, length_ms| SlotCopy {
        recording: Some(mbid(INSTRUMENTAL)),
        at_slot_length: true,
        heard: BTreeMap::from([(held.path.clone(), heard)]),
        ..track("copy/05 - Warm & Easy.mp3", QualityTier::Flac, length_ms)
    };
    assert_eq!(
        vec![Judgement::Distinct, Judgement::Distinct],
        verdicts(
            Some(&held),
            vec![heard(Heard::Alike, 183_000), heard(Heard::Holds, 190_000)],
            &music()
        ),
        "copies of two recording ids stay apart however they sound",
    );
}

#[test]
fn a_pair_needs_hearing_only_while_nothing_else_decides_it() {
    let held = SlotCopy {
        recording: Some(mbid(VOCAL)),
        ..track("01 - Song.flac", QualityTier::Flac, 200_000)
    };
    let other = |length_ms| track("copy/01 - Song.flac", QualityTier::Flac, length_ms);
    let cases = [
        ("a strict copy within 3 s", other(201_000), false),
        ("a copy 10 s longer", other(210_000), true),
        (
            "a loose copy within 3 s",
            SlotCopy {
                claim: Claim::Loose,
                ..other(201_000)
            },
            true,
        ),
        (
            "a copy of another recording id",
            SlotCopy {
                recording: Some(mbid(INSTRUMENTAL)),
                ..other(210_000)
            },
            false,
        ),
        (
            "a copy of unknown length",
            SlotCopy {
                length: None,
                ..other(0)
            },
            false,
        ),
        (
            "a copy of a tier the profile does not rank",
            SlotCopy {
                tier: QualityTier::Unknown,
                ..other(210_000)
            },
            false,
        ),
        (
            "a copy of the same audio payload",
            SlotCopy {
                heard: BTreeMap::from([(held.path.clone(), Heard::Payload)]),
                ..other(210_000)
            },
            false,
        ),
    ];
    for (case, copy, needs) in cases {
        assert_eq!(needs, copy.needs_hearing(&held, &music()), "{case}");
    }
}

#[test]
fn a_copy_ranking_equal_or_worse_is_redundant_and_a_better_one_replaces() {
    for (held_tier, copy_tier, expected) in [
        (QualityTier::Flac, QualityTier::Flac, Judgement::Redundant),
        (QualityTier::Mp3_320, QualityTier::Flac, Judgement::Replaces),
        (
            QualityTier::Flac,
            QualityTier::Mp3_320,
            Judgement::Redundant,
        ),
    ] {
        let held = track("01 - Song.flac", held_tier, 200_000);
        let copy = track("copy/01 - Song.flac", copy_tier, 200_000);
        assert_eq!(
            vec![expected],
            verdicts(Some(&held), vec![copy], &music()),
            "{held_tier:?} held, {copy_tier:?} copy"
        );
    }
}

#[test]
fn an_unknown_or_out_of_profile_tier_is_never_the_same_content() {
    for (held_tier, copy_tier) in [
        (QualityTier::WebDl1080p, QualityTier::Unknown),
        (QualityTier::Unknown, QualityTier::WebDl1080p),
        (QualityTier::WebDl1080p, QualityTier::WebDl2160p),
        (QualityTier::BluRay2160p, QualityTier::WebDl1080p),
    ] {
        let held = movie("Heat (1995).mkv", held_tier, 6_000_000);
        let copy = movie("copy/Heat (1995).mkv", copy_tier, 6_000_000);
        assert_eq!(
            vec![Judgement::Distinct],
            verdicts(Some(&held), vec![copy], &video()),
            "{held_tier:?} held, {copy_tier:?} copy"
        );
    }
}

#[test]
fn recording_ids_must_agree_when_both_copies_carry_one() {
    for (held_id, copy_id, expected) in [
        (Some(VOCAL), Some(VOCAL), Judgement::Redundant),
        (Some(VOCAL), Some(INSTRUMENTAL), Judgement::Distinct),
        (Some(VOCAL), None, Judgement::Redundant),
        (None, Some(VOCAL), Judgement::Redundant),
    ] {
        let held = SlotCopy {
            recording: held_id.map(mbid),
            ..track("01 - Song.flac", QualityTier::Flac, 200_000)
        };
        let copy = SlotCopy {
            recording: copy_id.map(mbid),
            ..track("copy/01 - Song.flac", QualityTier::Flac, 200_000)
        };
        assert_eq!(
            vec![expected],
            verdicts(Some(&held), vec![copy], &music()),
            "{held_id:?} held, {copy_id:?} copy"
        );
    }
}

#[test]
fn only_a_strict_claim_on_both_copies_makes_the_same_content() {
    for (held_claim, copy_claim, expected) in [
        (
            Claim::NumberAndTitle,
            Claim::NumberAndTitle,
            Judgement::Redundant,
        ),
        (
            Claim::RecordingId,
            Claim::NumberAndTitle,
            Judgement::Redundant,
        ),
        (
            Claim::NumberAndTitle,
            Claim::RecordingId,
            Judgement::Redundant,
        ),
        (Claim::NumberAndTitle, Claim::Loose, Judgement::Distinct),
        (Claim::Loose, Claim::RecordingId, Judgement::Distinct),
    ] {
        let held = SlotCopy {
            claim: held_claim,
            ..track("01 - Song.flac", QualityTier::Flac, 200_000)
        };
        let copy = SlotCopy {
            claim: copy_claim,
            ..track("copy/01 - Song.flac", QualityTier::Flac, 200_000)
        };
        assert_eq!(
            vec![expected],
            verdicts(Some(&held), vec![copy], &music()),
            "{held_claim:?} held, {copy_claim:?} copy"
        );
    }
}

#[test]
fn an_instrumental_claiming_a_held_vocal_slot_is_kept() {
    let vocal = track("04 - Living The Dream.flac", QualityTier::Flac, 227_290);
    let instrumental = SlotCopy {
        claim: Claim::Loose,
        ..track(
            "06 - Living The Dream (Instrumental).flac",
            QualityTier::Flac,
            227_160,
        )
    };
    assert_eq!(
        vec![Judgement::Distinct],
        verdicts(Some(&vocal), vec![instrumental], &music())
    );
    let remix = track(
        "02 - Rastar (Ursula 1000 Remix).flac",
        QualityTier::Flac,
        296_306,
    );
    let remix_instrumental = SlotCopy {
        claim: Claim::Loose,
        ..track(
            "03 - Rastar (Ursula 1000 Remix Instrumental).flac",
            QualityTier::Flac,
            296_306,
        )
    };
    assert_eq!(
        vec![Judgement::Distinct],
        verdicts(Some(&remix), vec![remix_instrumental], &music())
    );
}

#[test]
fn a_video_name_with_a_stack_marker_is_never_the_same_content() {
    for stem in [
        "Heat (1995) CD2",
        "Heat (1995) cd 2",
        "Heat (1995) Disc 1",
        "Heat.1995.part1",
        "Heat (1995) Part 2",
        "Heat.1995.pt.2",
        "Heat (1995) - pt2",
    ] {
        let held = movie("Heat (1995).mkv", QualityTier::WebDl1080p, 3_000_000);
        let part = movie(&format!("{stem}.mkv"), QualityTier::WebDl1080p, 3_000_000);
        assert_eq!(
            vec![Judgement::Distinct],
            verdicts(Some(&held), vec![part.clone()], &video()),
            "{stem} copy"
        );
        let plain = movie("copy/Heat (1995).mkv", QualityTier::WebDl1080p, 3_000_000);
        assert_eq!(
            vec![Judgement::Distinct],
            verdicts(Some(&part), vec![plain], &video()),
            "{stem} held"
        );
    }
}

#[test]
fn a_video_in_a_disc_folder_is_never_the_same_content() {
    let held = movie("CD1/Heat (1995).mkv", QualityTier::WebDl1080p, 3_000_000);
    let part = movie("CD2/Heat (1995).mkv", QualityTier::WebDl1080p, 3_000_000);
    assert_eq!(
        vec![Judgement::Distinct],
        verdicts(Some(&held), vec![part], &video())
    );
    let plain = movie("Heat (1995).mkv", QualityTier::WebDl1080p, 3_000_000);
    let in_disc = movie("Disc 2/Heat (1995).mkv", QualityTier::WebDl1080p, 3_000_000);
    assert_eq!(
        vec![Judgement::Distinct],
        verdicts(Some(&plain), vec![in_disc], &video())
    );
}

#[test]
fn a_word_holding_a_stack_word_is_no_stack_marker() {
    for stem in ["Departed (2006)", "Discovery (2001)", "Heat (1995) Part"] {
        let held = movie("Heat (1995).mkv", QualityTier::WebDl1080p, 3_000_000);
        let copy = movie(&format!("{stem}.mkv"), QualityTier::WebDl1080p, 3_000_000);
        assert_eq!(
            vec![Judgement::Redundant],
            verdicts(Some(&held), vec![copy], &video()),
            "{stem}"
        );
    }
}

#[test]
fn a_part_word_in_a_music_title_is_no_stack_marker() {
    for name in [
        "05 - Another Brick in the Wall, Pt. 2.flac",
        "01 - Symphony No. 5, Part 1.flac",
        "03 - Live at the Disc 2 Stage.flac",
    ] {
        let held = track(name, QualityTier::Flac, 240_000);
        let copy = track(&format!("copy/{name}"), QualityTier::Flac, 240_000);
        assert_eq!(
            vec![Judgement::Redundant],
            verdicts(Some(&held), vec![copy], &music()),
            "{name}"
        );
    }
}

#[test]
fn a_hi_res_copy_beats_a_cd_copy_at_the_same_tier() {
    let cd = SlotCopy {
        audio: Some(attributes(16, 44_100)),
        ..track("01 - Song.flac", QualityTier::Flac, 200_000)
    };
    let hi_res = SlotCopy {
        audio: Some(attributes(24, 192_000)),
        ..track("copy/01 - Song.m4a", QualityTier::Flac, 200_500)
    };
    assert_eq!(
        vec![Judgement::Replaces],
        verdicts(Some(&cd), vec![hi_res.clone()], &music())
    );
    assert_eq!(
        vec![Judgement::Redundant],
        verdicts(Some(&hi_res), vec![cd], &music())
    );
}

#[test]
fn every_copy_is_judged_against_the_winner_not_the_held_file() {
    let held = track("01 - Song.mp3", QualityTier::Mp3_320, 203_000);
    let better = track("flac/01 - Song.flac", QualityTier::Flac, 200_000);
    let six_seconds_off = track("other/01 - Song.mp3", QualityTier::Mp3_320, 206_000);
    assert_eq!(
        vec![Judgement::Replaces, Judgement::Distinct],
        verdicts(Some(&held), vec![better, six_seconds_off], &music())
    );
}

#[test]
fn twins_with_no_held_file_keep_the_best_and_the_rest_are_redundant() {
    let small = SlotCopy {
        size: 100,
        ..track("01 - Song.flac", QualityTier::Flac, 200_000)
    };
    let large = SlotCopy {
        size: 200,
        ..track("01 - Song (1).flac", QualityTier::Flac, 200_000)
    };
    assert_eq!(
        vec![Judgement::Redundant, Judgement::Distinct],
        verdicts(None, vec![small, large], &music())
    );
}

#[test]
fn the_winner_is_the_held_file_or_the_candidate_the_others_are_judged_against() {
    let held = track("01 - Song.mp3", QualityTier::Mp3_320, 203_000);
    let better = track("flac/01 - Song.flac", QualityTier::Flac, 200_000);
    let worse = track("copy/01 - Song.mp3", QualityTier::Mp3_320, 203_000);
    assert_eq!(
        (
            Some(Winner::Candidate(1)),
            Some(Winner::Held),
            Some(Winner::Candidate(0)),
            None,
        ),
        (
            winner_of(Some(&held), &[worse.clone(), better.clone()], &music()),
            winner_of(Some(&held), std::slice::from_ref(&worse), &music()),
            winner_of(None, &[better], &music()),
            winner_of(None, &[], &music()),
        ),
    );
}

#[test]
fn ties_go_to_the_held_file_then_the_title_folder_then_size_then_path() {
    let base = track("a/01 - Song.flac", QualityTier::Flac, 200_000);
    let held = SlotCopy {
        in_title_folder: false,
        size: 1,
        ..base.clone()
    };
    let in_folder = SlotCopy {
        path: PathBuf::from("/music/b/01 - Song.flac"),
        ..base.clone()
    };
    assert_eq!(
        vec![Judgement::Redundant],
        verdicts(Some(&held), vec![in_folder.clone()], &music())
    );
    let outside = SlotCopy {
        in_title_folder: false,
        size: 2_000,
        ..base.clone()
    };
    assert_eq!(
        vec![Judgement::Distinct, Judgement::Redundant],
        verdicts(None, vec![in_folder.clone(), outside], &music())
    );
    let larger = SlotCopy {
        size: 2_000,
        path: PathBuf::from("/music/z/01 - Song.flac"),
        ..base.clone()
    };
    assert_eq!(
        vec![Judgement::Redundant, Judgement::Distinct],
        verdicts(None, vec![in_folder.clone(), larger], &music())
    );
    assert_eq!(
        vec![Judgement::Distinct, Judgement::Redundant],
        verdicts(None, vec![base, in_folder], &music())
    );
}

#[test]
fn each_held_cut_is_judged_on_its_own() {
    let theatrical = movie(
        "Heat (1995) WEBDL-720p.mkv",
        QualityTier::WebDl720p,
        6_000_000,
    );
    let extended = movie(
        "Heat (1995) Bluray-1080p.mkv",
        QualityTier::BluRay1080p,
        7_000_000,
    );
    let candidate = movie(
        "new/Heat (1995) WEBDL-1080p.mkv",
        QualityTier::WebDl1080p,
        6_000_000,
    );
    assert_eq!(
        vec![Judgement::Replaces],
        verdicts(Some(&theatrical), vec![candidate.clone()], &video())
    );
    assert_eq!(
        vec![Judgement::Distinct],
        verdicts(Some(&extended), vec![candidate], &video())
    );
}

#[test]
fn a_candidate_keeps_its_own_facts_through_the_judgement() {
    let held = track("01 - Song.flac", QualityTier::Flac, 200_000);
    let copy = track("copy/01 - Song.flac", QualityTier::Flac, 200_000);
    assert_eq!(
        vec![Judged {
            copy: copy.clone(),
            judgement: Judgement::Redundant,
        }],
        judge(Some(&held), vec![copy], &music())
    );
}

#[test]
fn an_unknown_tier_reads_the_file_name_then_the_folder_name() {
    for (recorded, path, expected) in [
        (
            Some(QualityTier::BluRay720p),
            "/m/Heat (1995)/Heat (1995) WEBDL-1080p.mkv",
            QualityTier::BluRay720p,
        ),
        (
            Some(QualityTier::Unknown),
            "/m/Heat (1995)/Heat (1995) WEBDL-1080p.mkv",
            QualityTier::WebDl1080p,
        ),
        (
            None,
            "/m/Heat (1995)/Heat (1995) WEBDL-1080p.mkv",
            QualityTier::WebDl1080p,
        ),
        (
            None,
            "/m/Heat (1995)/Heat.1995.1080p.WEB-DL.x264-GRP.mkv",
            QualityTier::WebDl1080p,
        ),
        (
            None,
            "/m/Heat.1995.2160p.BluRay.REMUX/movie.mkv",
            QualityTier::BluRay2160p,
        ),
        (None, "/m/Heat (1995)/movie.mkv", QualityTier::Unknown),
    ] {
        assert_eq!(
            expected,
            effective_tier(recorded, Path::new(path)),
            "{path}"
        );
    }
}

#[test]
fn every_tier_the_naming_scheme_writes_reads_back_from_the_name() {
    let root = Path::new("/library");
    for tier in QualityTier::video_ladder()
        .iter()
        .copied()
        .filter(|tier| tier.is_classified())
    {
        let movie = naming::destination_path(root, "Heat", Some(1995), tier, "mkv");
        assert_eq!(tier, effective_tier(None, &movie), "{}", movie.display());
        let episode =
            naming::episode_destination_path(root, "Lost", 1, &[2], Some("Pilot"), tier, "mkv");
        assert_eq!(
            tier,
            effective_tier(None, &episode),
            "{}",
            episode.display()
        );
    }
}

#[test]
fn a_files_resolution_is_read_from_the_name_its_tier_is() {
    for (path, tier, resolution) in [
        (
            "/dl/Heat.1999.1080p.CAM.x264-GRP/Heat.1999.1080p.CAM.x264-GRP.mkv",
            QualityTier::Sdtv,
            Some(Resolution::R1080p),
        ),
        (
            "/dl/Heat.1999.1080p.BluRay.x264-GRP/movie.mkv",
            QualityTier::BluRay1080p,
            Some(Resolution::R1080p),
        ),
        (
            "/dl/Heat.1999.2160p.BluRay.x265-GRP/Heat.1999.720p.WEB-DL.x264-GRP.mkv",
            QualityTier::WebDl720p,
            Some(Resolution::R720p),
        ),
        (
            "/dl/Heat.1999.1080p.BluRay.x264-GRP/Heat.1999.576p.DVDRip.x264-GRP.mkv",
            QualityTier::BluRay1080p,
            Some(Resolution::R1080p),
        ),
        (
            "/dl/Heat.1999.480p.DVDRip.x264-GRP/movie.mkv",
            QualityTier::Sdtv,
            Some(Resolution::R480p),
        ),
        (
            "/m/Heat (1995)/Heat (1995) Bluray-1080p.mkv",
            QualityTier::BluRay1080p,
            Some(Resolution::R1080p),
        ),
        (
            "/dl/Heat.1999.1080p.BluRay.x264-GRP/Heat.1999.480p Bluray-1080p.mkv",
            QualityTier::BluRay1080p,
            Some(Resolution::R1080p),
        ),
        (
            "/dl/Heat.1999.1080p.SDTV.x264-GRP/Heat.1999.1080p SDTV.mkv",
            QualityTier::Sdtv,
            Some(Resolution::R1080p),
        ),
        ("/m/Heat (1995)/movie.mkv", QualityTier::Unknown, None),
    ] {
        assert_eq!(
            NamedTier { tier, resolution },
            named_tier(Path::new(path)),
            "{path}"
        );
    }
}

#[tokio::test]
async fn an_mp4_gives_the_length_its_movie_header_states() {
    let dir = tempfile::tempdir().expect("tempdir");
    let length = Duration::from_millis(6_123_456);
    let with_sound = cider_test_support::media_files::mp4_with_audio_track(length);
    let silent = cider_test_support::media_files::mp4_with_video_track_only(length);
    for (name, mp4) in [("Heat (1995).mp4", with_sound), ("Heat (1995).m4v", silent)] {
        let path = dir.path().join(name);
        std::fs::write(&path, mp4.expect("mp4")).expect("write mp4");
        assert_eq!(
            Some(length),
            media_length(&path).await.expect("read"),
            "{name}"
        );
    }
}

#[tokio::test]
async fn an_mkv_or_webm_gives_the_length_its_segment_states() {
    let dir = tempfile::tempdir().expect("tempdir");
    let length = Duration::from_millis(6_123_456);
    for name in ["Heat (1995).mkv", "Heat (1995).webm"] {
        let path = dir.path().join(name);
        let mkv = cider_test_support::media_files::mkv(length).expect("mkv");
        std::fs::write(&path, mkv).expect("write mkv");
        assert_eq!(
            Some(length),
            media_length(&path).await.expect("read"),
            "{name}"
        );
    }
}

#[tokio::test]
async fn a_length_is_read_of_exactly_the_containers_the_pages_go_by() {
    let dir = tempfile::tempdir().expect("tempdir");
    for (extension, whole, states_one) in [
        ("mkv", FILM_MKV, true),
        ("WebM", FILM_MKV, true),
        ("mp4", FILM_MP4, true),
        ("M4V", FILM_MP4, true),
        ("3gp", FILM_MP4, true),
        ("mov", FILM_MP4, false),
        ("avi", FILM_MKV, false),
        ("wmv", FILM_MKV, false),
        ("ts", FILM_MKV, false),
        ("m2ts", FILM_MKV, false),
    ] {
        let path = dir.path().join(format!("Heat (1995).{extension}"));
        std::fs::write(&path, whole).expect("write the video");
        let length = media_length(&path).await.expect("read");
        assert_eq!(
            (states_one, states_one),
            (states_a_length(&path), length.is_some()),
            "{extension}",
        );
    }
}

#[tokio::test]
async fn an_avi_or_a_bare_ebml_header_has_no_length() {
    let dir = tempfile::tempdir().expect("tempdir");
    for (name, header) in [
        ("Heat (1995).avi", AVI_HEADER.as_slice()),
        ("Heat (1995).mkv", EBML_HEADER.as_slice()),
    ] {
        let path = dir.path().join(name);
        std::fs::write(&path, header).expect("write");
        assert_eq!(None, media_length(&path).await.expect("read"), "{name}");
    }
}

#[tokio::test]
async fn a_file_lofty_reads_as_another_format_has_no_media_length() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("Song.mp3");
    std::fs::write(&path, cider_test_support::media_files::bare_mp3()).expect("write mp3");
    let tagged = lofty::read_from_path(&path).expect("lofty reads the mp3");
    assert!(matches!(tagged.file_type(), FileType::Mpeg));
    assert!(!tagged.properties().duration().is_zero());
    assert_eq!(None, media_length(&path).await.expect("read"));
}

fn verdicts(
    held: Option<&SlotCopy>,
    candidates: Vec<SlotCopy>,
    profile: &QualityProfile,
) -> Vec<Judgement> {
    judge(held, candidates, profile)
        .into_iter()
        .map(|judged| judged.judgement)
        .collect()
}

fn track(name: &str, tier: QualityTier, length_ms: u64) -> SlotCopy {
    SlotCopy {
        path: Path::new("/music/Artist/Album").join(name),
        tier,
        length: Some(Duration::from_millis(length_ms)),
        audio: None,
        claim: Claim::NumberAndTitle,
        recording: None,
        in_title_folder: true,
        size: 1_000,
        at_slot_length: false,
        image_of_slot: false,
        heard: BTreeMap::new(),
    }
}

fn movie(name: &str, tier: QualityTier, length_ms: u64) -> SlotCopy {
    SlotCopy {
        path: Path::new("/movies/Heat (1995)").join(name),
        ..track(name, tier, length_ms)
    }
}

fn attributes(bit_depth: u32, sample_rate_hz: u32) -> AudioAttributes {
    AudioAttributes {
        bitrate_kbps: None,
        bit_depth: Some(bit_depth),
        sample_rate_hz: Some(sample_rate_hz),
        length_secs: None,
    }
}

fn mbid(raw: &str) -> MbId {
    MbId::try_from(raw).expect("a valid mbid")
}

fn music() -> QualityProfile {
    profile(
        MediaType::Music,
        vec![QualityTier::Flac, QualityTier::Mp3_320, QualityTier::Mp3_V0],
    )
}

fn video() -> QualityProfile {
    profile(
        MediaType::Movies,
        vec![
            QualityTier::WebDl1080p,
            QualityTier::BluRay1080p,
            QualityTier::WebDl720p,
            QualityTier::BluRay720p,
        ],
    )
}

fn profile(media_type: MediaType, preferred_order: Vec<QualityTier>) -> QualityProfile {
    QualityProfile {
        name: "Profile".to_owned(),
        media_type,
        allowed: preferred_order.iter().copied().collect::<BTreeSet<_>>(),
        cutoff: preferred_order[0],
        preferred_order,
        upgrade_allowed: false,
        language: ProfileLanguage::Any,
    }
}
