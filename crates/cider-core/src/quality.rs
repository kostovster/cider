//! Quality model — the fixed tier ladder and the editable quality profiles
//! cider grabs against.

use std::collections::BTreeSet;

use crate::{MediaType, ProfileLanguage, Resolution};

/// A fixed quality tier the operator's profiles grab against.
///
/// For the VIDEO ladder, declaration order is worst → best, so the derived
/// `Ord` matches quality: `Sdtv < WebDl480p < ... < BluRay2160p`.
/// [`QualityTier::Unknown`] sorts below every classified tier. An `UnknownSource1080p` outranks
/// every 720p rung yet loses to a `WebDl1080p`.
///
/// The audio tiers are appended only to give them stable serde discriminants;
/// their `Ord` is NOT a quality ranking. Audio
/// quality preference is expressed through the profile's `preferred_order`
/// (see [`QualityProfile::preference_rank`]), never by comparing tiers.
// The audio variant names (`Mp3_320`, `Mp3_V0`, `Vorbis_High`, `Aac_256`) are
// the frozen serde storage discriminants pinned by the round-trip tests and
// seed SQL; camel-casing them would break that storage contract.
// allow-reason: variant names are a frozen serde storage contract (see above).
#[allow(non_camel_case_types)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum QualityTier {
    /// Resolution could not be determined from the release.
    Unknown,
    /// Standard-definition broadcast capture.
    Sdtv,
    /// 480p web download.
    WebDl480p,
    /// 480p Blu-ray.
    BluRay480p,
    /// 720p release with no identifiable source token. Off by
    /// default; opt in per profile.
    UnknownSource720p,
    /// 720p web download.
    WebDl720p,
    /// 720p Blu-ray.
    BluRay720p,
    /// 1080p release with no identifiable source token. Off by
    /// default; opt in per profile.
    UnknownSource1080p,
    /// 1080p web download.
    WebDl1080p,
    /// 1080p Blu-ray.
    BluRay1080p,
    /// 2160p release with no identifiable source token. Off by
    /// default; opt in per profile.
    UnknownSource2160p,
    /// 2160p web download.
    WebDl2160p,
    /// 2160p Blu-ray.
    BluRay2160p,
    /// Lossless FLAC audio.
    Flac,
    /// MP3 at a constant 320 kbps.
    Mp3_320,
    /// MP3 at the VBR V0 quality preset.
    Mp3_V0,
    /// High-quality Vorbis (Ogg) audio.
    Vorbis_High,
    /// AAC at 256 kbps.
    Aac_256,
    /// Any other audio source not in the named tiers above.
    AudioOther,
}

/// An editable quality profile cider grabs against. Profiles
/// are per media type and operator-CRUD-able.
///
/// Pure data-transfer type: fields are public because the profile carries
/// no internal invariant beyond what the constructor and consumers enforce
/// at use sites.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct QualityProfile {
    /// Operator-chosen display name.
    pub name: String,
    /// Which library this profile applies to.
    pub media_type: MediaType,
    /// Tiers eligible for grabbing. A release whose tier is absent is
    /// never grabbed regardless of other signals.
    pub allowed: BTreeSet<QualityTier>,
    /// Preference order, best → worst; an earlier tier outranks a later
    /// one when both are allowed.
    pub preferred_order: Vec<QualityTier>,
    /// Whether an import may bring in a copy ranked above the best held file,
    /// until a held file meets [`Self::cutoff`].
    pub upgrade_allowed: bool,
    /// Stop upgrading once a release at this tier exists.
    pub cutoff: QualityTier,
    /// The release language this profile admits ([`ProfileLanguage::admits`]):
    /// any language, or one the release must state unless it states the
    /// title's original language, several languages, or none.
    pub language: ProfileLanguage,
}

/// A copy better than the best file an item holds: one of the classified
/// tiers its profile allows and ranks above that file, of which there is at
/// least one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BetterCopy {
    held: QualityTier,
    above: BTreeSet<QualityTier>,
}

/// Why an item keeps its best held file as the best copy its profile takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeldStays {
    /// The profile takes no upgrades.
    UpgradesOff,
    /// The held file meets the profile's cutoff.
    CutoffMet { cutoff: QualityTier },
    /// The profile does not rank the held file's tier: it is `Unknown` or one
    /// the profile does not list.
    Unranked,
    /// The profile ranks no classified tier it allows above the held file.
    NothingRanksAbove,
}

impl QualityTier {
    /// Whether this tier is one of the resolved video tiers (anything but
    /// [`Self::Unknown`]).
    #[must_use]
    pub fn is_classified(self) -> bool {
        !matches!(self, Self::Unknown)
    }

    /// The resolution this tier grades; `None` for [`Self::Sdtv`], which grades
    /// a standard-definition or pre-release source at any resolution, for
    /// [`Self::Unknown`] and for the audio tiers.
    #[must_use]
    pub const fn resolution(self) -> Option<Resolution> {
        match self {
            Self::WebDl480p | Self::BluRay480p => Some(Resolution::R480p),
            Self::UnknownSource720p | Self::WebDl720p | Self::BluRay720p => Some(Resolution::R720p),
            Self::UnknownSource1080p | Self::WebDl1080p | Self::BluRay1080p => {
                Some(Resolution::R1080p)
            }
            Self::UnknownSource2160p | Self::WebDl2160p | Self::BluRay2160p => {
                Some(Resolution::R2160p)
            }
            Self::Unknown
            | Self::Sdtv
            | Self::Flac
            | Self::Mp3_320
            | Self::Mp3_V0
            | Self::Vorbis_High
            | Self::Aac_256
            | Self::AudioOther => None,
        }
    }

    /// The storage-contract string for this tier — the stable bareword a scalar
    /// column stores (matching its serde variant name, but without the JSON
    /// string quotes). Paired with [`parse`](Self::parse) for the scalar-column
    /// round trip.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "Unknown",
            Self::Sdtv => "Sdtv",
            Self::WebDl480p => "WebDl480p",
            Self::BluRay480p => "BluRay480p",
            Self::UnknownSource720p => "UnknownSource720p",
            Self::WebDl720p => "WebDl720p",
            Self::BluRay720p => "BluRay720p",
            Self::UnknownSource1080p => "UnknownSource1080p",
            Self::WebDl1080p => "WebDl1080p",
            Self::BluRay1080p => "BluRay1080p",
            Self::UnknownSource2160p => "UnknownSource2160p",
            Self::WebDl2160p => "WebDl2160p",
            Self::BluRay2160p => "BluRay2160p",
            Self::Flac => "Flac",
            Self::Mp3_320 => "Mp3_320",
            Self::Mp3_V0 => "Mp3_V0",
            Self::Vorbis_High => "Vorbis_High",
            Self::Aac_256 => "Aac_256",
            Self::AudioOther => "AudioOther",
        }
    }

    /// The tier for a stored [`as_str`](Self::as_str) discriminant, or `None`
    /// when the string names no tier.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Self::video_ladder()
            .iter()
            .chain(Self::audio_ladder())
            .copied()
            .find(|tier| tier.as_str() == value)
    }

    /// The video ladder — every tier a `movies` or `tv` profile may grab, in
    /// worst → best quality order (declaration order), including the
    /// resolution-only rungs interleaved at the bottom of their resolution
    /// block.
    #[must_use]
    pub const fn video_ladder() -> &'static [Self] {
        &[
            Self::Unknown,
            Self::Sdtv,
            Self::WebDl480p,
            Self::BluRay480p,
            Self::UnknownSource720p,
            Self::WebDl720p,
            Self::BluRay720p,
            Self::UnknownSource1080p,
            Self::WebDl1080p,
            Self::BluRay1080p,
            Self::UnknownSource2160p,
            Self::WebDl2160p,
            Self::BluRay2160p,
        ]
    }

    /// The audio ladder — every tier a `music` profile may grab, best → worst
    /// by preference (`Flac` first). This is preference order, not the derived
    /// `Ord` (whose audio segment is not quality-meaningful); the single source
    /// of truth for which tiers belong to a music profile.
    #[must_use]
    pub const fn audio_ladder() -> &'static [Self] {
        &[
            Self::Flac,
            Self::Mp3_320,
            Self::Mp3_V0,
            Self::Vorbis_High,
            Self::Aac_256,
            Self::AudioOther,
        ]
    }

    /// Whether a release of this tier is grabbed only when a search finds no
    /// copy of any other tier its profile allows: MP3 V0, the music profile's
    /// last resort.
    #[must_use]
    pub const fn is_last_resort(self) -> bool {
        matches!(self, Self::Mp3_V0)
    }

    /// The ladder of tiers a profile of `media_type` may grab — the video
    /// ladder for `movies`/`tv`, the audio ladder for `music`. A tier outside
    /// this ladder is not representable on the profile (an audio tier on a
    /// video profile, or the reverse).
    #[must_use]
    pub const fn ladder_for(media_type: MediaType) -> &'static [Self] {
        match media_type {
            MediaType::Movies | MediaType::Tv => Self::video_ladder(),
            MediaType::Music => Self::audio_ladder(),
        }
    }
}

impl QualityProfile {
    /// The tiers this profile allows, best first: its preferred order, then the
    /// allowed tiers it leaves out, with a last-resort tier after every other.
    #[must_use]
    pub fn ranked_tiers(&self) -> Vec<QualityTier> {
        let listed = self
            .preferred_order
            .iter()
            .copied()
            .filter(|tier| self.allows(*tier));
        let unlisted = self
            .allowed
            .iter()
            .copied()
            .filter(|tier| !self.preferred_order.contains(tier));
        let mut ranked: Vec<QualityTier> = listed.chain(unlisted).collect();
        ranked.sort_by_key(|tier| tier.is_last_resort());
        ranked
    }

    /// Whether `tier` may be grabbed under this profile.
    #[must_use]
    pub fn allows(&self, tier: QualityTier) -> bool {
        self.allowed.contains(&tier)
    }

    /// Rank of `tier` within [`Self::preferred_order`] — `0` is most
    /// preferred. `None` when the tier is not listed.
    #[must_use]
    pub fn preference_rank(&self, tier: QualityTier) -> Option<usize> {
        self.preferred_order
            .iter()
            .position(|listed| *listed == tier)
    }

    /// Whether `tier` is a classified tier [`Self::preferred_order`] lists.
    #[must_use]
    pub fn ranks(&self, tier: QualityTier) -> bool {
        tier.is_classified() && self.preference_rank(tier).is_some()
    }

    /// How many distinct allowed tiers [`Self::preferred_order`] lists ahead of
    /// `tier`; an allowed tier it leaves out ranks just past every listed one.
    #[must_use]
    pub fn tier_rank(&self, tier: QualityTier) -> u8 {
        let ahead: BTreeSet<QualityTier> = self
            .preferred_order
            .iter()
            .copied()
            .take_while(|listed| *listed != tier)
            .filter(|listed| self.allows(*listed))
            .collect();
        // A set holds at most one of each `QualityTier` variant, far below
        // `u8::MAX`.
        ahead.iter().fold(0_u8, |rank, _tier| rank.strict_add(1))
    }

    /// Whether `best`, the most-preferred tier an item already holds, has
    /// reached [`Self::cutoff`]: it ranks at the cutoff or better in
    /// [`Self::preferred_order`]. Upgrading stops there, so an item
    /// at its cutoff is as good as this profile will make it.
    ///
    /// A cutoff absent from `preferred_order` is met only by an equally unranked
    /// `best`, never by a ranked one, so a stray cutoff never stops the
    /// upgrades of ranked files.
    #[must_use]
    pub fn cutoff_met(&self, best: QualityTier) -> bool {
        match (
            self.preference_rank(self.cutoff),
            self.preference_rank(best),
        ) {
            (Some(cutoff), Some(best)) => best <= cutoff,
            (Some(_), None) => false,
            (None, best) => best.is_none(),
        }
    }

    /// Whether an item holding files of `tiers` is as good as this profile will
    /// make it, so it may stop being watched: the most-preferred
    /// of `tiers`, the file the import gate weighs, meets
    /// [`Self::cutoff_met`]. A file of unknown quality (`None`) never counts,
    /// and an unranked cutoff is never met here, although `cutoff_met` lets an
    /// equally unranked tier meet it for the upgrade gate: an unranked
    /// `Unknown` or `AudioOther` file must not unmonitor an item.
    #[must_use]
    pub fn best_meets_cutoff<I>(&self, tiers: I) -> bool
    where
        I: IntoIterator<Item = Option<QualityTier>>,
    {
        self.preference_rank(self.cutoff).is_some()
            && self
                .best_held(tiers.into_iter().flatten())
                .is_some_and(|best| self.cutoff_met(best))
    }

    /// The tier of `held` this profile ranks first, a tier it does not rank
    /// coming last; `None` when `held` is empty.
    #[must_use]
    pub fn best_held<I>(&self, held: I) -> Option<QualityTier>
    where
        I: IntoIterator<Item = QualityTier>,
    {
        held.into_iter()
            .min_by_key(|tier| self.preference_rank(*tier).unwrap_or(usize::MAX))
    }

    /// The better copy an item whose best held file is of tier `best` may take
    /// under this profile, else why it keeps that file.
    pub fn better_copy(&self, best: QualityTier) -> Result<BetterCopy, HeldStays> {
        if !self.upgrade_allowed {
            return Err(HeldStays::UpgradesOff);
        }
        if self.cutoff_met(best) {
            return Err(HeldStays::CutoffMet {
                cutoff: self.cutoff,
            });
        }
        if !self.ranks(best) {
            return Err(HeldStays::Unranked);
        }
        self.ranked_above(best).ok_or(HeldStays::NothingRanksAbove)
    }

    /// The classified tiers this profile allows and ranks above `held`, a tier
    /// it does not rank ranking below every ranked one, whatever its upgrade
    /// switch and cutoff; `None` when there is none.
    #[must_use]
    pub fn ranked_above(&self, held: QualityTier) -> Option<BetterCopy> {
        let held_rank = self
            .preference_rank(held)
            .unwrap_or(self.preferred_order.len());
        let above = self
            .preferred_order
            .iter()
            .take(held_rank)
            .copied()
            .filter(|tier| tier.is_classified() && self.allows(*tier))
            .collect();
        BetterCopy::new(held, above)
    }
}

impl BetterCopy {
    fn new(held: QualityTier, above: BTreeSet<QualityTier>) -> Option<Self> {
        (!above.is_empty()).then(|| {
            let better = Self { held, above };
            debug_assert!(better.invariant_held());
            better
        })
    }

    /// Whether a copy of `tier` is better than the held file.
    #[must_use]
    pub fn admits(&self, tier: QualityTier) -> bool {
        self.above.contains(&tier)
    }

    fn invariant_held(&self) -> bool {
        !self.above.is_empty()
            && !self.above.contains(&self.held)
            && self.above.iter().all(|tier| tier.is_classified())
    }
}

#[cfg(test)]
mod test {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
    use std::collections::BTreeSet;

    use super::{BetterCopy, HeldStays, QualityProfile, QualityTier};
    use crate::{MediaType, ProfileLanguage, Resolution};

    #[test]
    fn each_video_tier_grades_its_resolution_and_sdtv_none() {
        assert_eq!(
            vec![
                (QualityTier::Unknown, None),
                (QualityTier::Sdtv, None),
                (QualityTier::WebDl480p, Some(Resolution::R480p)),
                (QualityTier::BluRay480p, Some(Resolution::R480p)),
                (QualityTier::UnknownSource720p, Some(Resolution::R720p)),
                (QualityTier::WebDl720p, Some(Resolution::R720p)),
                (QualityTier::BluRay720p, Some(Resolution::R720p)),
                (QualityTier::UnknownSource1080p, Some(Resolution::R1080p)),
                (QualityTier::WebDl1080p, Some(Resolution::R1080p)),
                (QualityTier::BluRay1080p, Some(Resolution::R1080p)),
                (QualityTier::UnknownSource2160p, Some(Resolution::R2160p)),
                (QualityTier::WebDl2160p, Some(Resolution::R2160p)),
                (QualityTier::BluRay2160p, Some(Resolution::R2160p)),
            ],
            QualityTier::video_ladder()
                .iter()
                .map(|tier| (*tier, tier.resolution()))
                .collect::<Vec<_>>(),
        );
        assert!(
            QualityTier::audio_ladder()
                .iter()
                .all(|tier| tier.resolution().is_none())
        );
    }

    fn profile() -> QualityProfile {
        QualityProfile {
            name: "HD English".to_owned(),
            media_type: MediaType::Movies,
            allowed: BTreeSet::from([
                QualityTier::WebDl1080p,
                QualityTier::BluRay1080p,
                QualityTier::WebDl720p,
            ]),
            preferred_order: vec![
                QualityTier::BluRay1080p,
                QualityTier::WebDl1080p,
                QualityTier::WebDl720p,
            ],
            upgrade_allowed: true,
            cutoff: QualityTier::BluRay1080p,
            language: ProfileLanguage::Any,
        }
    }

    #[test]
    fn ordering_runs_worst_to_best() {
        // The full worst → best video chain, including the resolution-only
        // rungs at the bottom of each resolution block.
        assert!(QualityTier::Unknown < QualityTier::Sdtv);
        assert!(QualityTier::Sdtv < QualityTier::WebDl480p);
        assert!(QualityTier::WebDl480p < QualityTier::BluRay480p);
        assert!(QualityTier::BluRay480p < QualityTier::UnknownSource720p);
        assert!(QualityTier::UnknownSource720p < QualityTier::WebDl720p);
        assert!(QualityTier::WebDl720p < QualityTier::BluRay720p);
        assert!(QualityTier::BluRay720p < QualityTier::UnknownSource1080p);
        assert!(QualityTier::UnknownSource1080p < QualityTier::WebDl1080p);
        assert!(QualityTier::WebDl1080p < QualityTier::BluRay1080p);
        assert!(QualityTier::BluRay1080p < QualityTier::UnknownSource2160p);
        assert!(QualityTier::UnknownSource2160p < QualityTier::WebDl2160p);
        assert!(QualityTier::WebDl2160p < QualityTier::BluRay2160p);
    }

    #[test]
    fn resolution_only_rungs_sit_at_the_bottom_of_their_resolution_block() {
        // Each `UnknownSource<res>` sorts BELOW the same resolution's `WebDl`
        // rung (a known source outranks an unknown one at equal resolution)…
        assert!(QualityTier::UnknownSource720p < QualityTier::WebDl720p);
        assert!(QualityTier::UnknownSource1080p < QualityTier::WebDl1080p);
        assert!(QualityTier::UnknownSource2160p < QualityTier::WebDl2160p);
        // …and ABOVE the previous resolution's best rung (resolution is the
        // primary axis: a sourceless 1080p still beats a Blu-ray 720p).
        assert!(QualityTier::BluRay480p < QualityTier::UnknownSource720p);
        assert!(QualityTier::BluRay720p < QualityTier::UnknownSource1080p);
        assert!(QualityTier::BluRay1080p < QualityTier::UnknownSource2160p);
    }

    #[test]
    fn unknown_stays_below_every_tier() {
        // `Unknown` must remain at ordinal 0 — below the whole video chain
        // (including the resolution-only rungs) and every appended audio tier.
        assert!(QualityTier::Unknown < QualityTier::Sdtv);
        assert!(QualityTier::Unknown < QualityTier::UnknownSource720p);
        assert!(QualityTier::Unknown < QualityTier::Flac);
        assert!(QualityTier::Unknown < QualityTier::AudioOther);
    }

    #[test]
    fn audio_tiers_are_appended_after_the_video_chain() {
        // The audio tiers were appended AFTER `BluRay2160p`. If anyone inserts
        // a new tier after the video chain, the derived `Ord` shifts and this
        // trips — pinning the whole video chain's ordinal below the audio set.
        // (Inserting the resolution-only rungs mid-chain is fine: they stay
        // below `BluRay2160p`.)
        assert!(QualityTier::BluRay2160p < QualityTier::Flac);
        assert!(QualityTier::UnknownSource720p < QualityTier::Flac);
        assert!(QualityTier::WebDl1080p < QualityTier::Flac);
        assert!(QualityTier::BluRay2160p < QualityTier::AudioOther);
    }

    #[test]
    fn audio_tiers_keep_declaration_order() {
        // Flac > Mp3_320 > Mp3_V0 > Vorbis_High > Aac_256 > AudioOther in
        // declaration (worst-to-best derived `Ord` means later = greater).
        assert!(QualityTier::Flac < QualityTier::Mp3_320);
        assert!(QualityTier::Mp3_320 < QualityTier::Mp3_V0);
        assert!(QualityTier::Mp3_V0 < QualityTier::Vorbis_High);
        assert!(QualityTier::Vorbis_High < QualityTier::Aac_256);
        assert!(QualityTier::Aac_256 < QualityTier::AudioOther);
    }

    #[test]
    fn audio_tiers_are_classified() {
        // Only `Unknown` is unclassified; every audio tier is classified.
        assert!(QualityTier::Flac.is_classified());
        assert!(QualityTier::Mp3_320.is_classified());
        assert!(QualityTier::AudioOther.is_classified());
    }

    #[cfg(feature = "serde")]
    #[test]
    fn audio_tiers_serialize_to_their_exact_storage_discriminant() {
        // The seed SQL ("High Quality" music profile) and the quality-profile
        // `allowed` / `preferred_order` JSON arrays store these exact quoted
        // strings via serde. (Scalar columns such as `track_files.quality` store
        // the bareword `as_str` form instead — see `parse`.) The serde contract
        // is frozen: a rename is a storage break, so the literals are pinned here.
        for (tier, json) in [
            (QualityTier::Flac, "\"Flac\""),
            (QualityTier::Mp3_320, "\"Mp3_320\""),
            (QualityTier::Mp3_V0, "\"Mp3_V0\""),
            (QualityTier::Vorbis_High, "\"Vorbis_High\""),
            (QualityTier::Aac_256, "\"Aac_256\""),
            (QualityTier::AudioOther, "\"AudioOther\""),
        ] {
            assert_eq!(
                json,
                serde_json::to_string(&tier).expect("serialize tier"),
                "the {tier:?} storage discriminant is frozen",
            );
            let back: QualityTier = serde_json::from_str(json).expect("deserialize tier");
            assert_eq!(tier, back);
        }
    }

    #[cfg(feature = "serde")]
    #[test]
    fn as_str_matches_the_serde_discriminant_for_every_tier() {
        // `as_str` is the wire string used in place of `{:?}` Debug rendering;
        // it must stay byte-identical to the frozen serde discriminant for
        // every variant or stored quality strings drift from the API surface.
        for tier in [
            QualityTier::Unknown,
            QualityTier::Sdtv,
            QualityTier::WebDl480p,
            QualityTier::BluRay480p,
            QualityTier::UnknownSource720p,
            QualityTier::WebDl720p,
            QualityTier::BluRay720p,
            QualityTier::UnknownSource1080p,
            QualityTier::WebDl1080p,
            QualityTier::BluRay1080p,
            QualityTier::UnknownSource2160p,
            QualityTier::WebDl2160p,
            QualityTier::BluRay2160p,
            QualityTier::Flac,
            QualityTier::Mp3_320,
            QualityTier::Mp3_V0,
            QualityTier::Vorbis_High,
            QualityTier::Aac_256,
            QualityTier::AudioOther,
        ] {
            let json = serde_json::to_string(&tier).expect("serialize tier");
            assert_eq!(format!("\"{}\"", tier.as_str()), json);
        }
    }

    #[test]
    fn parse_is_the_inverse_of_as_str_for_every_tier() {
        // The bareword scalar-column round trip: `parse(as_str(t)) == t` for
        // every tier, so a `track_files.quality` value written by `as_str`
        // decodes back to the same tier.
        for tier in [
            QualityTier::Unknown,
            QualityTier::Sdtv,
            QualityTier::WebDl480p,
            QualityTier::BluRay480p,
            QualityTier::UnknownSource720p,
            QualityTier::WebDl720p,
            QualityTier::BluRay720p,
            QualityTier::UnknownSource1080p,
            QualityTier::WebDl1080p,
            QualityTier::BluRay1080p,
            QualityTier::UnknownSource2160p,
            QualityTier::WebDl2160p,
            QualityTier::BluRay2160p,
            QualityTier::Flac,
            QualityTier::Mp3_320,
            QualityTier::Mp3_V0,
            QualityTier::Vorbis_High,
            QualityTier::Aac_256,
            QualityTier::AudioOther,
        ] {
            assert_eq!(Some(tier), QualityTier::parse(tier.as_str()));
        }
    }

    #[cfg(feature = "serde")]
    #[test]
    fn resolution_only_tiers_round_trip_serde_and_bareword() {
        // The three resolution-only rungs persist by NAME in the
        // quality-profile JSON arrays (serde form) and in scalar `quality`
        // columns (bareword `as_str` form). Pin both storage discriminants so a
        // rename is caught as the storage break it would be — no migration
        // exists because there is nothing but the name to migrate.
        for (tier, name) in [
            (QualityTier::UnknownSource720p, "UnknownSource720p"),
            (QualityTier::UnknownSource1080p, "UnknownSource1080p"),
            (QualityTier::UnknownSource2160p, "UnknownSource2160p"),
        ] {
            assert_eq!(name, tier.as_str());
            assert_eq!(Some(tier), QualityTier::parse(name));
            let json = serde_json::to_string(&tier).expect("serialize tier");
            assert_eq!(format!("\"{name}\""), json);
            let back: QualityTier = serde_json::from_str(&json).expect("deserialize tier");
            assert_eq!(tier, back);
        }
    }

    #[test]
    fn parse_rejects_unknown_and_json_quoted_strings() {
        assert_eq!(None, QualityTier::parse("Bogus"));
        assert_eq!(None, QualityTier::parse(""));
        // A JSON-quoted discriminant is NOT a bareword tier — the scalar column
        // stores the bareword form, so the quoted form must not parse.
        assert_eq!(None, QualityTier::parse("\"Flac\""));
    }

    const ALL_TIERS: [QualityTier; 19] = [
        QualityTier::Unknown,
        QualityTier::Sdtv,
        QualityTier::WebDl480p,
        QualityTier::BluRay480p,
        QualityTier::UnknownSource720p,
        QualityTier::WebDl720p,
        QualityTier::BluRay720p,
        QualityTier::UnknownSource1080p,
        QualityTier::WebDl1080p,
        QualityTier::BluRay1080p,
        QualityTier::UnknownSource2160p,
        QualityTier::WebDl2160p,
        QualityTier::BluRay2160p,
        QualityTier::Flac,
        QualityTier::Mp3_320,
        QualityTier::Mp3_V0,
        QualityTier::Vorbis_High,
        QualityTier::Aac_256,
        QualityTier::AudioOther,
    ];

    #[test]
    fn video_ladder_carries_the_resolution_only_rungs_in_block() {
        let video = QualityTier::video_ladder();
        // The three rungs sit in the video ladder, each immediately
        // before its resolution's WebDl rung.
        for (rung, web_dl) in [
            (QualityTier::UnknownSource720p, QualityTier::WebDl720p),
            (QualityTier::UnknownSource1080p, QualityTier::WebDl1080p),
            (QualityTier::UnknownSource2160p, QualityTier::WebDl2160p),
        ] {
            let rung_idx = video.iter().position(|t| *t == rung).expect("rung present");
            let web_idx = video
                .iter()
                .position(|t| *t == web_dl)
                .expect("webdl present");
            assert_eq!(rung_idx + 1, web_idx, "{rung:?} sits just below {web_dl:?}");
        }
        // No audio tier leaks into the video ladder.
        assert!(!video.contains(&QualityTier::Flac));
        assert!(!video.contains(&QualityTier::AudioOther));
    }

    #[test]
    fn audio_ladder_is_the_exact_audio_block_best_first() {
        assert_eq!(
            QualityTier::audio_ladder(),
            [
                QualityTier::Flac,
                QualityTier::Mp3_320,
                QualityTier::Mp3_V0,
                QualityTier::Vorbis_High,
                QualityTier::Aac_256,
                QualityTier::AudioOther,
            ]
        );
    }

    #[test]
    fn the_two_ladders_partition_every_tier_exactly_once() {
        let mut union: Vec<QualityTier> = QualityTier::video_ladder().to_vec();
        union.extend_from_slice(QualityTier::audio_ladder());
        // Every variant appears, and none appears twice.
        assert_eq!(union.len(), ALL_TIERS.len());
        let unique: BTreeSet<QualityTier> = union.iter().copied().collect();
        assert_eq!(unique.len(), ALL_TIERS.len());
        for tier in ALL_TIERS {
            assert!(unique.contains(&tier), "{tier:?} is in exactly one ladder");
        }
    }

    #[test]
    fn ladder_for_routes_media_type_to_its_ladder() {
        assert_eq!(
            QualityTier::ladder_for(MediaType::Movies),
            QualityTier::video_ladder()
        );
        assert_eq!(
            QualityTier::ladder_for(MediaType::Tv),
            QualityTier::video_ladder()
        );
        assert_eq!(
            QualityTier::ladder_for(MediaType::Music),
            QualityTier::audio_ladder()
        );
    }

    #[test]
    fn unknown_is_not_classified() {
        assert!(!QualityTier::Unknown.is_classified());
        assert!(QualityTier::WebDl1080p.is_classified());
    }

    #[test]
    fn allows_reflects_membership() {
        let p = profile();
        assert!(p.allows(QualityTier::WebDl1080p));
        assert!(!p.allows(QualityTier::WebDl2160p));
        assert!(!p.allows(QualityTier::Unknown));
    }

    #[test]
    fn tier_rank_counts_the_distinct_allowed_tiers_listed_ahead() {
        let p = QualityProfile {
            preferred_order: vec![
                QualityTier::BluRay1080p,
                QualityTier::BluRay1080p,
                QualityTier::WebDl2160p,
                QualityTier::WebDl1080p,
            ],
            ..profile()
        };
        assert_eq!(
            [0, 1, 2],
            [
                p.tier_rank(QualityTier::BluRay1080p),
                p.tier_rank(QualityTier::WebDl1080p),
                p.tier_rank(QualityTier::WebDl720p),
            ],
            "a repeated or disallowed listing counts no tier, and an unlisted allowed tier ranks past every listed one",
        );
    }

    #[test]
    fn preference_rank_orders_by_position() {
        let p = profile();
        assert_eq!(Some(0), p.preference_rank(QualityTier::BluRay1080p));
        assert_eq!(Some(1), p.preference_rank(QualityTier::WebDl1080p));
        assert_eq!(Some(2), p.preference_rank(QualityTier::WebDl720p));
        assert_eq!(None, p.preference_rank(QualityTier::WebDl2160p));
    }

    #[test]
    fn a_profile_ranks_only_the_classified_tiers_its_order_lists() {
        let mut p = four_k_profile();
        p.allowed.insert(QualityTier::WebDl480p);
        assert_eq!(
            [true, true, false, false, false],
            [
                QualityTier::WebDl2160p,
                QualityTier::WebDl720p,
                QualityTier::WebDl480p,
                QualityTier::Unknown,
                QualityTier::UnknownSource2160p,
            ]
            .map(|tier| p.ranks(tier)),
            "the profile ranks the tiers its order lists, never an allowed tier it leaves \
             out, an unknown one or one it does not list",
        );
    }

    #[test]
    fn a_ranked_cutoff_is_met_by_its_own_tier_and_every_better_ranked_one() {
        let p = QualityProfile {
            cutoff: QualityTier::WebDl1080p,
            ..profile()
        };
        assert_eq!(
            [true, true, false, false, false],
            [
                QualityTier::BluRay1080p,
                QualityTier::WebDl1080p,
                QualityTier::WebDl720p,
                QualityTier::WebDl2160p,
                QualityTier::Unknown,
            ]
            .map(|best| p.cutoff_met(best)),
            "the cutoff and what ranks above it meet it; a lower or unranked tier does not",
        );
    }

    #[test]
    fn an_unranked_cutoff_is_met_only_by_an_unranked_tier() {
        let p = QualityProfile {
            cutoff: QualityTier::WebDl2160p,
            ..profile()
        };
        assert_eq!(
            [false, false, true, true],
            [
                QualityTier::BluRay1080p,
                QualityTier::WebDl720p,
                QualityTier::WebDl2160p,
                QualityTier::Unknown,
            ]
            .map(|best| p.cutoff_met(best)),
            "a cutoff missing from the preferred order never stops a ranked tier's upgrades",
        );
    }

    #[test]
    fn the_best_of_an_items_files_decides_whether_it_is_at_its_cutoff() {
        let p = QualityProfile {
            cutoff: QualityTier::WebDl1080p,
            ..profile()
        };
        assert_eq!(
            [true, true, false, false, false],
            [
                vec![Some(QualityTier::WebDl720p), Some(QualityTier::WebDl1080p)],
                vec![None, Some(QualityTier::BluRay1080p)],
                vec![Some(QualityTier::WebDl720p), Some(QualityTier::WebDl2160p)],
                vec![None],
                Vec::new(),
            ]
            .map(|tiers| p.best_meets_cutoff(tiers)),
            "a ranked best at or above the cutoff meets it; a lower or unranked best, a \
             file of unknown quality alone, or no file does not",
        );
    }

    #[test]
    fn nothing_is_at_an_unranked_cutoff() {
        let p = QualityProfile {
            cutoff: QualityTier::WebDl2160p,
            ..profile()
        };
        assert_eq!(
            [false, false],
            [
                vec![Some(QualityTier::WebDl2160p)],
                vec![Some(QualityTier::Unknown)],
            ]
            .map(|tiers| p.best_meets_cutoff(tiers)),
            "an unranked file meets an unranked cutoff for the upgrade gate, never to \
             unmonitor an item",
        );
    }

    #[test]
    fn the_best_held_tier_is_the_one_the_profile_ranks_first_an_unranked_one_last() {
        let p = four_k_profile();
        assert_eq!(
            [
                Some(QualityTier::BluRay1080p),
                Some(QualityTier::WebDl720p),
                Some(QualityTier::Unknown),
                None,
            ],
            [
                vec![QualityTier::WebDl1080p, QualityTier::BluRay1080p],
                vec![QualityTier::Unknown, QualityTier::WebDl720p],
                vec![QualityTier::Unknown],
                Vec::new(),
            ]
            .map(|held| p.best_held(held)),
            "the profile's order picks the best held tier, an unranked tier only when \
             nothing ranked is held, and nothing held has none",
        );
    }

    #[test]
    fn a_profile_that_allows_upgrades_wants_only_tiers_ranked_above_the_best_held_file() {
        let p = four_k_profile();
        let admitted = |better: BetterCopy| {
            QualityTier::video_ladder()
                .iter()
                .copied()
                .filter(|tier| better.admits(*tier))
                .collect::<Vec<_>>()
        };
        let better_than = |held: Vec<QualityTier>| {
            p.best_held(held)
                .map(|best| p.better_copy(best))
                .expect("a held tier")
                .expect("a better copy below the cutoff")
        };
        assert_eq!(
            [
                vec![QualityTier::WebDl2160p],
                vec![QualityTier::BluRay1080p, QualityTier::WebDl2160p],
                vec![
                    QualityTier::WebDl720p,
                    QualityTier::WebDl1080p,
                    QualityTier::BluRay1080p,
                    QualityTier::WebDl2160p,
                ],
            ],
            [
                admitted(better_than(vec![
                    QualityTier::BluRay1080p,
                    QualityTier::WebDl1080p,
                ])),
                admitted(better_than(vec![QualityTier::WebDl1080p])),
                admitted(
                    p.ranked_above(QualityTier::Unknown)
                        .expect("every ranked tier is above an unranked one"),
                ),
            ],
            "only the tiers the profile ranks above the best held file are a better copy; \
             every ranked tier ranks above an unranked held tier",
        );
    }

    #[test]
    fn no_better_copy_is_taken_with_upgrades_off_at_the_cutoff_or_with_nothing_ranked_above() {
        let upgrades_off = QualityProfile {
            upgrade_allowed: false,
            ..four_k_profile()
        };
        let music = QualityProfile {
            name: "Lossless".to_owned(),
            media_type: MediaType::Music,
            allowed: BTreeSet::from([QualityTier::Flac, QualityTier::Mp3_320]),
            preferred_order: vec![QualityTier::Flac, QualityTier::Mp3_320],
            upgrade_allowed: false,
            cutoff: QualityTier::Flac,
            language: ProfileLanguage::Any,
        };
        let unranked_cutoff = QualityProfile {
            cutoff: QualityTier::BluRay2160p,
            ..four_k_profile()
        };
        assert_eq!(
            [
                Err(HeldStays::UpgradesOff),
                Err(HeldStays::UpgradesOff),
                Err(HeldStays::CutoffMet {
                    cutoff: QualityTier::WebDl2160p,
                }),
                Err(HeldStays::NothingRanksAbove),
            ],
            [
                upgrades_off.better_copy(QualityTier::WebDl720p),
                music.better_copy(QualityTier::Mp3_320),
                four_k_profile().better_copy(QualityTier::WebDl2160p),
                unranked_cutoff.better_copy(QualityTier::WebDl2160p),
            ]
            .map(|better| better.map(|_better| ())),
            "upgrades off, a held file at the cutoff and a held file the profile ranks first \
             each keep the held file",
        );
    }

    #[test]
    fn a_held_file_of_a_tier_the_profile_does_not_rank_takes_no_better_copy() {
        let p = four_k_profile();
        assert_eq!(
            [Err(HeldStays::Unranked), Err(HeldStays::Unranked)],
            [
                p.better_copy(QualityTier::Unknown),
                p.better_copy(QualityTier::WebDl480p)
            ],
            "neither an unclassified tier nor one the profile does not list is placed below \
             a copy it ranks",
        );
    }

    #[test]
    fn an_unknown_tier_ranked_above_the_held_file_is_no_better_copy() {
        let unknown_first = QualityProfile {
            name: "Unknown first".to_owned(),
            media_type: MediaType::Movies,
            allowed: BTreeSet::from([QualityTier::Unknown, QualityTier::WebDl720p]),
            preferred_order: vec![QualityTier::Unknown, QualityTier::WebDl720p],
            upgrade_allowed: true,
            cutoff: QualityTier::Unknown,
            language: ProfileLanguage::Any,
        };
        assert_eq!(
            Err(HeldStays::NothingRanksAbove),
            unknown_first.better_copy(QualityTier::WebDl720p),
            "only a classified tier ranked above the held file is a better copy",
        );
    }

    #[test]
    fn ranked_tiers_put_a_last_resort_after_every_other_allowed_tier() {
        let music = QualityProfile {
            name: "High Quality".to_owned(),
            media_type: MediaType::Music,
            allowed: BTreeSet::from([
                QualityTier::Flac,
                QualityTier::Mp3_V0,
                QualityTier::Vorbis_High,
                QualityTier::Aac_256,
            ]),
            preferred_order: vec![
                QualityTier::Mp3_V0,
                QualityTier::Flac,
                QualityTier::Vorbis_High,
                QualityTier::Mp3_320,
            ],
            upgrade_allowed: false,
            cutoff: QualityTier::Flac,
            language: ProfileLanguage::Any,
        };
        assert_eq!(
            vec![
                QualityTier::Flac,
                QualityTier::Vorbis_High,
                QualityTier::Aac_256,
                QualityTier::Mp3_V0,
            ],
            music.ranked_tiers(),
            "listed allowed tiers first, then the unlisted allowed one, MP3 V0 last and \
             a listed but disallowed tier left out",
        );
    }

    fn four_k_profile() -> QualityProfile {
        let order = vec![
            QualityTier::WebDl2160p,
            QualityTier::BluRay1080p,
            QualityTier::WebDl1080p,
            QualityTier::WebDl720p,
        ];
        QualityProfile {
            name: "4K".to_owned(),
            media_type: MediaType::Movies,
            allowed: order.iter().copied().collect(),
            preferred_order: order,
            upgrade_allowed: true,
            cutoff: QualityTier::WebDl2160p,
            language: ProfileLanguage::Any,
        }
    }
}
