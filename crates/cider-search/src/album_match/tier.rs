use cider_core::{AudioAttributes, AudioFormat, QualityTier};

/// The tier of one file, or `None` when it is not in a format cider imports:
/// the audio filter and the tiering are one pass, so a `None` here both drops
/// the file from the track-count gate and excludes it from the folder tier.
pub(super) fn file_tier(filename: &str, audio: Option<&AudioAttributes>) -> Option<QualityTier> {
    AudioFormat::of_file_name(filename)
        .map(|format| format.tier(audio.copied().unwrap_or_default()))
}

// The audio ladder with the profile's allowed tiers put in its ranking's order
// on the rungs they hold, so a tier the profile leaves out keeps its ladder
// place: a better file outside the profile still never lowers a folder's tier.
pub(super) fn tier_order(ranked_tiers: &[QualityTier]) -> Vec<QualityTier> {
    let mut ranked = ranked_tiers.iter().copied();
    QualityTier::audio_ladder()
        .iter()
        .filter_map(|rung| {
            if ranked_tiers.contains(rung) {
                ranked.next()
            } else {
                Some(*rung)
            }
        })
        .collect()
}

// A folder is only as good as its weakest file: the tier `order` (best first)
// puts last.
pub(super) fn folder_tier(tiers: &[QualityTier], order: &[QualityTier]) -> Option<QualityTier> {
    tiers.iter().copied().max_by_key(|tier| {
        order
            .iter()
            .position(|rung| rung == tier)
            .unwrap_or(usize::MAX)
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use cider_core::{AudioAttributes, QualityTier};

    use super::{file_tier, folder_tier, tier_order};

    fn attrs(bitrate: Option<u32>) -> AudioAttributes {
        AudioAttributes {
            bitrate_kbps: bitrate,
            bit_depth: None,
            sample_rate_hz: None,
            length_secs: None,
        }
    }

    #[test]
    fn lossless_extensions_tier_flac() {
        for ext in ["flac", "wav", "alac"] {
            assert_eq!(
                Some(QualityTier::Flac),
                file_tier(&format!("song.{ext}"), None)
            );
        }
    }

    #[test]
    fn formats_the_import_refuses_are_not_audio() {
        for ext in ["ape", "wv", "aiff", "aif", "dsf", "dff"] {
            assert_eq!(None, file_tier(&format!("song.{ext}"), None), "{ext}");
        }
    }

    #[test]
    fn mp3_splits_on_the_320_floor() {
        assert_eq!(
            Some(QualityTier::Mp3_320),
            file_tier("s.mp3", Some(&attrs(Some(320))))
        );
        assert_eq!(
            Some(QualityTier::Mp3_V0),
            file_tier("s.mp3", Some(&attrs(Some(256))))
        );
        assert_eq!(
            Some(QualityTier::Mp3_V0),
            file_tier("s.mp3", None),
            "an absent bitrate tiers below 320"
        );
    }

    #[test]
    fn ogg_and_m4a_map_to_their_tiers() {
        assert_eq!(Some(QualityTier::Vorbis_High), file_tier("s.ogg", None));
        assert_eq!(Some(QualityTier::Vorbis_High), file_tier("s.opus", None));
        assert_eq!(Some(QualityTier::Aac_256), file_tier("s.m4a", None));
        assert_eq!(Some(QualityTier::Aac_256), file_tier("s.aac", None));
    }

    #[test]
    fn non_audio_extensions_are_not_audio() {
        for ext in ["jpg", "cue", "log", "txt", "nfo", "m3u"] {
            assert_eq!(None, file_tier(&format!("x.{ext}"), None));
        }
    }

    #[test]
    fn folder_tier_is_the_worst_rung() {
        let order = QualityTier::audio_ladder();
        assert_eq!(
            Some(QualityTier::Mp3_320),
            folder_tier(&[QualityTier::Flac, QualityTier::Mp3_320], order)
        );
        assert_eq!(
            Some(QualityTier::Flac),
            folder_tier(&[QualityTier::Flac], order)
        );
        assert_eq!(None, folder_tier(&[], order));
    }

    #[test]
    fn the_tier_order_follows_the_ranking_on_the_rungs_its_tiers_hold() {
        assert_eq!(
            (
                vec![
                    QualityTier::Flac,
                    QualityTier::Mp3_320,
                    QualityTier::Vorbis_High,
                    QualityTier::Mp3_V0,
                    QualityTier::Aac_256,
                    QualityTier::AudioOther,
                ],
                QualityTier::audio_ladder().to_vec(),
            ),
            (
                tier_order(&[
                    QualityTier::Flac,
                    QualityTier::Mp3_320,
                    QualityTier::Vorbis_High,
                    QualityTier::Mp3_V0,
                ]),
                tier_order(&[QualityTier::Mp3_320]),
            ),
        );
    }
}
