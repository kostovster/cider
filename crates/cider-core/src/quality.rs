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
mod test;
