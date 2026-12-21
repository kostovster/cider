//! Fixed-weight release scoring against a quality profile.
//!
//! The scorer is pure and deterministic: identical inputs always produce
//! an identical [`MatchScore`]. Every weight is a named `const`; there is
//! no per-component tuning surface.

use std::collections::BTreeMap;

use jiff::Timestamp;

use cider_core::{
    AudioCodec, DAY, LanguageCode, MediaType, ProfileLanguage, QualityProfile, QualityTier,
    ReleaseLanguages, ReleaseProtocol, Source, TargetTitles,
};
use cider_parser::{ParsedRelease, SourceKind};

pub const COMPONENT_TIER: &str = "tier";
const COMPONENT_SOURCE: &str = "source";
const COMPONENT_GROUP: &str = "group";
const COMPONENT_SEEDERS: &str = "seeders";
const COMPONENT_AVAILABILITY: &str = "availability";
const COMPONENT_AGE: &str = "age";
const COMPONENT_PRERELEASE: &str = "prerelease";
const COMPONENT_PROMO: &str = "promo";
const COMPONENT_LANGUAGE: &str = "language";
const COMPONENT_DISC_OR_3D: &str = "disc_or_3d";

// Large enough that a disallowed release can never outrank an allowed one, whatever its other signals sum to.
const WEIGHT_TIER_DISALLOWED: i32 = -1_000_000;
const WEIGHT_TIER_ALLOWED_BASE: i32 = 1_000;
// Points removed per step down the profile's `preferred_order`, so an earlier (more preferred) tier scores strictly higher than a later one.
const WEIGHT_TIER_RANK_STEP: i32 = 10;
// Below every other allowed tier's credit by more than every other component
// can add (at most +100, at least -15), so a last-resort copy never outranks
// one of another allowed tier, yet clears the disqualification threshold.
const WEIGHT_TIER_LAST_RESORT_BASE: i32 = 500;

// Bonus for a Blu-ray-family source (cleanest disc pull).
const WEIGHT_SOURCE_BLURAY: i32 = 30;
const WEIGHT_SOURCE_WEB: i32 = 20;
const WEIGHT_SOURCE_BROADCAST: i32 = 5;

const WEIGHT_PREFERRED_GROUP: i32 = 50;

const WEIGHT_SEEDERS_LOW: i32 = 5;
const WEIGHT_SEEDERS_MID: i32 = 10;
const WEIGHT_SEEDERS_HIGH: i32 = 20;
// A Usenet release has no seeders; an indexer listing it means its articles are
// on the provider, which is what a well-seeded torrent promises.
const WEIGHT_USENET_AVAILABILITY: i32 = WEIGHT_SEEDERS_HIGH;
// Upper bound (exclusive) of the low seeder bucket.
const SEEDERS_LOW_CEILING: u32 = 10;
// Upper bound (exclusive) of the mid seeder bucket.
const SEEDERS_MID_CEILING: u32 = 100;

const WEIGHT_AGE_STALE: i32 = -15;
const AGE_PENALTY_DAYS: i32 = 30;

// As large as [`WEIGHT_TIER_DISALLOWED`] so a disqualified release can never outrank any kept one, and so [`MatchScore::is_disqualified`] detects it from the total whatever the other components sum to.
const WEIGHT_PRERELEASE_DISQUALIFIED: i32 = -1_000_000;

// Same magnitude as the other two cliffs so [`MatchScore::is_disqualified`] detects it and no promo release can outrank a kept one.
const WEIGHT_PROMO_DISQUALIFIED: i32 = -1_000_000;

// Same magnitude as the other cliffs, so `MatchScore::is_disqualified` detects
// it and no refused release can outrank a kept one.
const WEIGHT_LANGUAGE_REFUSED: i32 = -1_000_000;

// Same magnitude as the other cliffs, so `MatchScore::is_disqualified` detects
// it and no disc image or 3D copy can outrank a kept release.
const WEIGHT_DISC_OR_3D_DISQUALIFIED: i32 = -1_000_000;

// A single disqualification cliff is `-1_000_000`; real component sums never reach this magnitude, so any total at or below half of one cliff can only come from a cliff firing.
const DISQUALIFIED_TOTAL_THRESHOLD: i32 = WEIGHT_TIER_DISALLOWED / 2;

/// A release's score against a profile, broken down by component. `total`
/// is always the sum of `components`' values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchScore {
    /// Sum of every component value.
    pub total: i32,
    /// Per-component contribution, keyed by a stable component name.
    pub components: BTreeMap<&'static str, i32>,
}

impl MatchScore {
    /// Whether a disqualifying cliff fired for this release — a tier outside
    /// the profile's allowed set, a prerelease source dropped because no home
    /// release is out yet, a title advertising promo/companion
    /// content rather than the feature, a video title naming a disc image or a
    /// 3D copy, or language tags naming only languages the profile does not
    /// admit.
    #[must_use]
    pub const fn is_disqualified(&self) -> bool {
        disqualifies(self.total)
    }
}

#[must_use]
pub const fn disqualifies(total: i32) -> bool {
    total <= DISQUALIFIED_TOTAL_THRESHOLD
}

/// Why a release the search saw was dropped, when the drop is worth surfacing.
///
/// Only the drops an operator may need to act on carry a
/// reason, so the RSS/search loops can surface "seen but unmatched" releases
/// while staying silent on the healthy ones (a classified tier the profile
/// excludes, or a prerelease drop).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnmatchedReason {
    /// The title yielded no recognised source, resolution, or audio codec — the
    /// parser extracted nothing to classify, the strongest parser-gap signal.
    Unparsed,
    /// A quality dimension parsed but the release mapped to no known tier (e.g. a
    /// source with no resolution, or a 576p release which has no rung) — a softer
    /// signal that may be an unsupported quality or a parser mapping gap.
    UnrecognizedQuality,
    /// A Soulseek album folder the matcher saw but rejected — a wrong track
    /// count, a disallowed format tier, or a filename set that failed the fuzzy
    /// title gate. Surfaced in the per-tick unmatched tally
    /// so a folder that could not be matched is visible, not silently dropped.
    AlbumFolderRejected,
    /// The title advertised promo or companion content rather than the feature,
    /// so the promo cliff dropped it. Not a parser gap — the parser read
    /// the title correctly — but reported all the same, because the cliff is the
    /// one drop keyed on *wording*: a release it takes for a trailer and the
    /// operator takes for the feature is invisible otherwise.
    PromoContent,
    /// The video release's title names a disc image or a 3D copy, so the
    /// disc-or-3D cliff dropped it.
    // Reported for the same reason as `PromoContent`: the drop is decided by
    // the release's wording.
    DiscImageOr3d,
    /// The release's language tags name only languages its profile does not
    /// admit, so the language cliff dropped it.
    // Reported for the same reason as `PromoContent`: the drop is decided by
    // the release's wording, so a vocabulary misfire must stay visible.
    WrongLanguage,
}

impl UnmatchedReason {
    /// Stable lowercase label for the structured `reason` log field.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unparsed => "unparsed",
            Self::UnrecognizedQuality => "unrecognized_quality",
            Self::AlbumFolderRejected => "album_folder_rejected",
            Self::PromoContent => "promo_content",
            Self::DiscImageOr3d => "disc_image_or_3d",
            Self::WrongLanguage => "wrong_language",
        }
    }
}

/// Classify why a scored release was dropped, returning [`Some`] only when the
/// drop is worth surfacing and [`None`] for a kept release or a healthy
/// policy rejection.
#[must_use]
pub fn unmatched_reason(
    parsed: &ParsedRelease,
    score: &MatchScore,
    tier_source: TierSource,
) -> Option<UnmatchedReason> {
    // Only a dropped (disqualified) release can be "seen but unmatched".
    if !score.is_disqualified() {
        return None;
    }
    // A promo/companion-content drop is reported: it is decided by the
    // release's wording, so a marker set that misfires drops the feature itself,
    // and the drop must be visible to the operator rather than silent. It is
    // checked first because the tier is beside the point once it has fired.
    if fired(score, COMPONENT_PROMO) {
        return Some(UnmatchedReason::PromoContent);
    }
    // Like the language refusal, reported only when the tier cliff did not
    // also fire, so a tier drop does not crowd the per-tick sample.
    if fired(score, COMPONENT_DISC_OR_3D) {
        return (!fired(score, COMPONENT_TIER)).then_some(UnmatchedReason::DiscImageOr3d);
    }
    // A prerelease source dropped because no home release is out yet is a
    // healthy policy rejection: the parser read the source correctly and the
    // drop refused what it said.
    if fired(score, COMPONENT_PRERELEASE) {
        return None;
    }
    // A language refusal is reported only when language alone decided the drop:
    // a release the profile's tier set also excludes stays a silent policy drop,
    // so it does not crowd the per-tick sample.
    if fired(score, COMPONENT_LANGUAGE) && !fired(score, COMPONENT_TIER) {
        return Some(UnmatchedReason::WrongLanguage);
    }
    // A release whose tier IS recognised but excluded by the profile, or whose
    // title names a format cider never imports, is a healthy policy drop; only
    // an Unknown tier is a parser-gap suspect.
    if release_tier(parsed, tier_source) != Some(QualityTier::Unknown) {
        return None;
    }
    Some(
        if parsed.source.is_none() && parsed.resolution.is_none() && parsed.audio_codec.is_none() {
            UnmatchedReason::Unparsed
        } else {
            UnmatchedReason::UnrecognizedQuality
        },
    )
}

fn fired(score: &MatchScore, component: &str) -> bool {
    score.components.get(component).copied().unwrap_or(0) < 0
}

/// How the promo/companion-content and disc-or-3D cliffs are scoped for one
/// release.
///
/// The marker sets are fixed; what differs between callers is *where* a
/// single-word marker may fire, because each is an ordinary word a real title
/// can own.
#[derive(Debug, Clone, Copy)]
pub struct MarkerScope<'scope> {
    choice: Scope<'scope>,
}

// Private so an **empty** `Target` is unrepresentable: an empty exemption set is the aggressive rule wearing the targeted variant's name.
#[derive(Debug, Clone, Copy)]
enum Scope<'scope> {
    // A marker occurrence inside one of their runs is part of the target's own name, not a companion tag.
    Target(&'scope TargetTitles),
    // A caller with no target cannot tell a film called *The Interview* from an interview about one.
    PastTitle(&'scope str),
}

impl<'scope> MarkerScope<'scope> {
    /// The scope for a search that named `targets`, falling back to
    /// `parsed_title` when it named none. The one place that choice is made, so
    /// no caller can hand the cliff an empty exemption set — which would apply
    /// the targeted rule's aggression with nothing to exempt against.
    #[must_use]
    pub fn for_search(targets: &'scope TargetTitles, parsed_title: &'scope str) -> Self {
        Self {
            choice: if targets.is_empty() {
                Scope::PastTitle(parsed_title)
            } else {
                Scope::Target(targets)
            },
        }
    }

    /// The scope for a caller with no library target at all.
    #[must_use]
    pub const fn past_title(parsed_title: &'scope str) -> Self {
        Self {
            choice: Scope::PastTitle(parsed_title),
        }
    }

    // One marker cliff's predicate pair, each read for the scope it was written for.
    fn fires(
        self,
        title: &str,
        for_target: fn(&str, &TargetTitles) -> bool,
        past_title: fn(&str, &str) -> bool,
    ) -> bool {
        match self.choice {
            Scope::Target(targets) => for_target(title, targets),
            Scope::PastTitle(run) => past_title(title, run),
        }
    }
}

/// The raw, non-parsed signals the scorer weighs alongside the parsed
/// release and the profile.
#[derive(Debug, Clone)]
pub struct ReleaseSignals<'signals> {
    /// The release title exactly as the indexer advertised it. The scorer reads
    /// it for the promo/companion-content and disc-or-3D cliffs, which key on wording
    /// [`ParsedRelease`] discards — the parse carries dimensions, not the title.
    /// Passing the raw title rather than a caller-computed verdict keeps the
    /// marker set in one place, so a new call site cannot forget to apply it.
    pub title: &'signals str,
    /// Which titles the promo and disc-or-3D cliffs must treat as this
    /// release's own, or the release's parsed title run when the search names
    /// no target.
    pub marker_scope: MarkerScope<'signals>,
    /// The network the release is downloaded over.
    pub protocol: ReleaseProtocol,
    /// Seeder count, when the tracker reported it.
    pub seeders: Option<u32>,
    /// Publication time as reported by the tracker.
    pub published_at: Timestamp,
    /// Reference "now" the age penalty measures against.
    pub now: Timestamp,
    /// Release groups the operator prefers; a match earns a bonus.
    pub preferred_groups: &'signals [String],
    /// Whether the searched movie has no home release (digital or physical)
    /// out yet. When `true`, cam, telesync, telecine and workprint releases
    /// are disqualified.
    pub before_home_release: bool,
    /// What the release's quality tier is read from.
    pub tier_source: TierSource,
    /// The language the searched title was made in, or `None` when unknown. A
    /// release tagged with it passes the language cliff whatever the profile
    /// language.
    pub original_language: Option<&'signals LanguageCode>,
}

/// What a release's quality tier is read from, decided by the caller that
/// knows where the release came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TierSource {
    /// An indexer release: its title, else its audio rung with `category_codec`
    /// implied (`None` for a video search or a release in no music category).
    Title {
        /// The audio codec the indexer's music category implies, read only when
        /// the title yields no tier of its own.
        category_codec: Option<AudioCodec>,
    },
    /// A Soulseek folder: the tier of its files, whatever its name says.
    Files(QualityTier),
}

/// The tier a release ranks on, or `None` when it would rank on its audio rung
/// and its title names only music formats cider never imports (APE, WavPack,
/// DSD, AIFF), which disqualifies it whatever the profile allows.
#[must_use]
pub fn release_tier(parsed: &ParsedRelease, source: TierSource) -> Option<QualityTier> {
    match source {
        TierSource::Files(tier) => Some(tier),
        TierSource::Title { category_codec } => {
            let audio_only = parsed.source.is_none() && parsed.resolution.is_none();
            let audio_rung =
                audio_only || (category_codec.is_some() && !parsed.quality_tier().is_classified());
            let unimportable = parsed
                .audio_codec
                .is_some_and(AudioCodec::is_unimportable_music_format);
            (!(audio_rung && unimportable)).then(|| effective_tier(parsed, category_codec))
        }
    }
}

// A title naming no tier of its own (`Artist - Album (2008)`, `Album WEB FLAC`)
// in a music category ranks on its audio rung, its own codec before the
// category's; a title naming a tier keeps it.
fn effective_tier(parsed: &ParsedRelease, category_codec: Option<AudioCodec>) -> QualityTier {
    match parsed.quality_tier() {
        QualityTier::Unknown => {
            category_codec.map_or(QualityTier::Unknown, |codec| parsed.audio_tier(Some(codec)))
        }
        classified => classified,
    }
}

/// Score a parsed release against the profile and its raw signals.
///
/// The tier component is a cliff: a tier outside `profile.allowed` gets
/// `WEIGHT_TIER_DISALLOWED`, so it can never outrank an allowed tier
/// whatever the other components sum to. Among allowed tiers, an earlier
/// position in `profile.preferred_order` scores strictly higher.
#[must_use]
pub fn score(
    parsed: &ParsedRelease,
    profile: &QualityProfile,
    signals: &ReleaseSignals<'_>,
) -> MatchScore {
    let tier = release_tier(parsed, signals.tier_source);
    let components = BTreeMap::from([
        (COMPONENT_TIER, tier_component(tier, profile)),
        (COMPONENT_SOURCE, source_component(parsed.source)),
        (
            COMPONENT_GROUP,
            group_component(parsed.release_group.as_deref(), signals.preferred_groups),
        ),
        seeder_component(signals.protocol, signals.seeders),
        (
            COMPONENT_AGE,
            age_component(
                signals.protocol,
                signals.seeders,
                signals.published_at,
                signals.now,
            ),
        ),
        (
            COMPONENT_PRERELEASE,
            prerelease_component(parsed.source, signals.before_home_release),
        ),
        (COMPONENT_PROMO, promo_component(signals)),
        (
            COMPONENT_DISC_OR_3D,
            disc_or_3d_component(signals, profile.media_type),
        ),
        (
            COMPONENT_LANGUAGE,
            language_component(
                profile.language,
                parsed.language.as_ref(),
                signals.original_language,
            ),
        ),
    ]);
    let total = components.values().sum();
    MatchScore { total, components }
}

fn tier_component(tier: Option<QualityTier>, profile: &QualityProfile) -> i32 {
    let Some(tier) = tier.filter(|tier| profile.allows(*tier)) else {
        return WEIGHT_TIER_DISALLOWED;
    };
    let base = if tier.is_last_resort() {
        WEIGHT_TIER_LAST_RESORT_BASE
    } else {
        WEIGHT_TIER_ALLOWED_BASE
    };
    // A rank is at most one per `QualityTier` variant, so its penalty stays below
    // either base.
    base.strict_sub(i32::from(profile.tier_rank(tier)).strict_mul(WEIGHT_TIER_RANK_STEP))
}

fn source_component(source: Option<Source>) -> i32 {
    source.map_or(0, |source| match SourceKind::of(source) {
        SourceKind::BluRay => WEIGHT_SOURCE_BLURAY,
        SourceKind::Web => WEIGHT_SOURCE_WEB,
        SourceKind::Broadcast | SourceKind::StandardDef => WEIGHT_SOURCE_BROADCAST,
    })
}

fn group_component(release_group: Option<&str>, preferred_groups: &[String]) -> i32 {
    release_group
        .filter(|group| preferred_groups.iter().any(|preferred| preferred == group))
        .map_or(0, |_group| WEIGHT_PREFERRED_GROUP)
}

fn seeder_component(protocol: ReleaseProtocol, seeders: Option<u32>) -> (&'static str, i32) {
    match protocol {
        ReleaseProtocol::Usenet => (COMPONENT_AVAILABILITY, WEIGHT_USENET_AVAILABILITY),
        ReleaseProtocol::Torrent | ReleaseProtocol::Soulseek => {
            (COMPONENT_SEEDERS, seeder_bucket(seeders))
        }
    }
}

fn seeder_bucket(seeders: Option<u32>) -> i32 {
    match seeders {
        Some(count) if SEEDERS_MID_CEILING <= count => WEIGHT_SEEDERS_HIGH,
        Some(count) if SEEDERS_LOW_CEILING <= count => WEIGHT_SEEDERS_MID,
        Some(count) if 0 < count => WEIGHT_SEEDERS_LOW,
        _ => 0,
    }
}

// A Usenet release's age is its retention, not staleness; a known seeder count
// already says whether an older torrent is alive.
fn age_component(
    protocol: ReleaseProtocol,
    seeders: Option<u32>,
    published_at: Timestamp,
    now: Timestamp,
) -> i32 {
    match protocol {
        ReleaseProtocol::Torrent | ReleaseProtocol::Soulseek
            if seeders.is_none() && DAY * AGE_PENALTY_DAYS < now.duration_since(published_at) =>
        {
            WEIGHT_AGE_STALE
        }
        ReleaseProtocol::Usenet | ReleaseProtocol::Torrent | ReleaseProtocol::Soulseek => 0,
    }
}

// Detection runs over the [`cider_core::clean_title`] fold of the title so punctuation cannot hide a marker, and matches whole tokens only.
fn promo_component(signals: &ReleaseSignals<'_>) -> i32 {
    let promo = signals.marker_scope.fires(
        signals.title,
        cider_core::is_promo_content_for_target,
        cider_core::is_promo_content_past_title,
    );
    if promo { WEIGHT_PROMO_DISQUALIFIED } else { 0 }
}

// Music is never read: an album name's words are no video copy form.
fn disc_or_3d_component(signals: &ReleaseSignals<'_>, media_type: MediaType) -> i32 {
    let names_one = match media_type {
        MediaType::Music => false,
        MediaType::Movies | MediaType::Tv => signals.marker_scope.fires(
            signals.title,
            cider_core::is_disc_image_or_3d_for_target,
            cider_core::is_disc_image_or_3d_past_title,
        ),
    };
    if names_one {
        WEIGHT_DISC_OR_3D_DISQUALIFIED
    } else {
        0
    }
}

fn language_component(
    language: ProfileLanguage,
    release: Option<&ReleaseLanguages>,
    original: Option<&LanguageCode>,
) -> i32 {
    if language.admits(release, original) {
        0
    } else {
        WEIGHT_LANGUAGE_REFUSED
    }
}

// Only the pre-release sources (theatre captures, reel transfers, unfinished cuts) are dropped; every other source (including the screener variants and SD rips) is unaffected.
fn prerelease_component(source: Option<Source>, before_home_release: bool) -> i32 {
    if before_home_release
        && matches!(
            source,
            Some(Source::Cam | Source::Telesync | Source::Telecine | Source::Workprint)
        )
    {
        WEIGHT_PRERELEASE_DISQUALIFIED
    } else {
        0
    }
}

#[cfg(test)]
mod test {
    #![allow(
        clippy::expect_used,
        clippy::unwrap_used,
        clippy::panic,
        reason = "tests may panic to signal failure"
    )]
    use std::collections::BTreeSet;

    use jiff::{SignedDuration, Timestamp};

    use cider_core::{
        AudioCodec, Language, LanguageCode, MediaType, ProfileLanguage, QualityProfile,
        QualityTier, ReleaseProtocol, Resolution, Source, TargetTitles,
    };
    use cider_parser::ParsedRelease;

    use super::{
        COMPONENT_DISC_OR_3D, COMPONENT_LANGUAGE, COMPONENT_PROMO, MarkerScope, MatchScore,
        ReleaseSignals, TierSource, UnmatchedReason, WEIGHT_DISC_OR_3D_DISQUALIFIED,
        WEIGHT_LANGUAGE_REFUSED, WEIGHT_PROMO_DISQUALIFIED, effective_tier, release_tier, score,
        unmatched_reason,
    };

    // A title carrying no promo marker, so the promo cliff contributes zero and the test under it measures only the component it is about.
    const NEUTRAL_TITLE: &str = "Fight Club 1999 1080p BluRay x264-FLUX";
    const FANTASTIC_BEASTS: &str = "Fantastic Beasts and Where to Find Them";
    const FANTASTIC_BEASTS_BD25_3D: &str = "Fantastic.Beasts.And.Where.To.Find.Them.2016.1080p.BD25.3D.Blu-ray.Re-Encoded.MVC.DTS-HD.MA.5.1-LEGiON-Rakuvfinhel";
    const FANTASTIC_BEASTS_REMUX: &str =
        "Fantastic.Beasts.And.Where.To.Find.Them.2016.1080p.BluRay.remux.AVC.TrueHD.7.1-GRP";
    // An Italian-only release name.
    const BASTILLE_ITALIAN: &str =
        "Bastille Day - Il colpo del secolo (2016) WEBRip 1080p x264 EAC3 ITA-Lullozzo";
    // A RuTracker name carrying only dubs, no original track.
    const UGLY_AMERICANS_DUB_ONLY: &str = "Ugly Americans / S1E1-14 (14) 1-17 (17) (Devin Clark, Aaron Augenblick) [2010-2012, WEB-DL 720p] Dub [Paramount Comedy] + MVO [2x2, Nice-Media] + Sub (Rus, Eng)";
    // A KOREAN-tagged release of a Korean-original film.
    const PARASITE_KOREAN: &str = "Parasite 2019 KOREAN 1080p BluRay x264-REGRET";
    // Music names the parser reads a language or the original marker in, or once did.
    const MUSIC_NAMES_WITH_LANGUAGE_WORDS: [&str; 5] = [
        "Little Feat - Chinese Work Songs [2000] [FLAC]",
        "Dread a Dub",
        "Enter Shikari - The Mindsweep (2015) [Japanese Edition]",
        "Orchestral Manoeuvres in the Dark - 1981 - Architecture and Morality {Virgin – CDID12} (1983 German Reissue) [FLAC]",
        "Blu - Album - 2021 - The Original Color Blue Demos",
    ];

    fn profile() -> QualityProfile {
        QualityProfile {
            name: "HD English".to_owned(),
            media_type: MediaType::Movies,
            allowed: BTreeSet::from([
                QualityTier::BluRay1080p,
                QualityTier::WebDl1080p,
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

    fn parsed(source: Option<Source>, resolution: Option<Resolution>) -> ParsedRelease {
        ParsedRelease {
            source,
            resolution,
            ..ParsedRelease::default()
        }
    }

    fn signals(seeders: Option<u32>, preferred_groups: &[String]) -> ReleaseSignals<'_> {
        let now = "2026-05-29T00:00:00Z".parse::<Timestamp>().unwrap();
        ReleaseSignals {
            title: NEUTRAL_TITLE,
            marker_scope: MarkerScope::past_title(""),
            protocol: ReleaseProtocol::Torrent,
            seeders,
            published_at: now,
            now,
            preferred_groups,
            before_home_release: false,
            tier_source: TierSource::Title {
                category_codec: None,
            },
            original_language: None,
        }
    }

    #[test]
    fn a_music_category_hint_no_longer_rescues_a_release_carrying_a_video_resolution() {
        // The audio-category hint fires only on the `Unknown` fallthrough. A
        // sourceless 1080p title classifies on its own
        // resolution-only rung and the hint is bypassed. That is the
        // honest answer — a 1080p title in a music search is a concert video,
        // not an album — and the music profile, which allows no video rung,
        // drops it.
        assert_eq!(
            QualityTier::UnknownSource1080p,
            effective_tier(
                &parsed(None, Some(Resolution::R1080p)),
                Some(AudioCodec::Flac),
            ),
        );
        // The rescue still fires where it was meant to: a codec-less music
        // title with no video dimensions at all, and a sourceless SD release,
        // which has no rung of its own.
        assert_eq!(
            QualityTier::Flac,
            effective_tier(&parsed(None, None), Some(AudioCodec::Flac)),
        );
        assert_eq!(
            QualityTier::Flac,
            effective_tier(
                &parsed(None, Some(Resolution::R480p)),
                Some(AudioCodec::Flac),
            ),
        );
    }

    fn audio(codec: AudioCodec) -> ParsedRelease {
        ParsedRelease {
            audio_codec: Some(codec),
            ..ParsedRelease::default()
        }
    }

    #[test]
    fn audio_release_in_music_profile_is_not_disqualified() {
        // A real FLAC music release scored against a music profile
        // (Flac/Mp3_320/Vorbis_High allowed) must NOT hit the disqualification
        // cliff that `search_targeted_diagnosed` filters on.
        let music = QualityProfile {
            name: "High Quality".to_owned(),
            media_type: MediaType::Music,
            allowed: BTreeSet::from([
                QualityTier::Flac,
                QualityTier::Mp3_320,
                QualityTier::Vorbis_High,
            ]),
            preferred_order: vec![
                QualityTier::Flac,
                QualityTier::Mp3_320,
                QualityTier::Vorbis_High,
            ],
            upgrade_allowed: true,
            cutoff: QualityTier::Flac,
            language: ProfileLanguage::Any,
        };
        let no_groups: Vec<String> = Vec::new();
        let scored = score(
            &audio(AudioCodec::Flac),
            &music,
            &signals(Some(20), &no_groups),
        );
        assert!(
            !scored.is_disqualified(),
            "an allowed FLAC release must not be disqualified: {scored:?}",
        );
    }

    fn music_profile() -> QualityProfile {
        QualityProfile {
            name: "High Quality".to_owned(),
            media_type: MediaType::Music,
            allowed: BTreeSet::from([
                QualityTier::Flac,
                QualityTier::Mp3_320,
                QualityTier::Vorbis_High,
            ]),
            preferred_order: vec![
                QualityTier::Flac,
                QualityTier::Mp3_320,
                QualityTier::Vorbis_High,
            ],
            upgrade_allowed: true,
            cutoff: QualityTier::Flac,
            language: ProfileLanguage::Any,
        }
    }

    fn music_signals(category_codec: Option<AudioCodec>) -> ReleaseSignals<'static> {
        let now = "2026-05-29T00:00:00Z".parse::<Timestamp>().unwrap();
        ReleaseSignals {
            title: NEUTRAL_TITLE,
            marker_scope: MarkerScope::past_title(""),
            protocol: ReleaseProtocol::Torrent,
            seeders: Some(14),
            published_at: now,
            now,
            preferred_groups: &[],
            before_home_release: false,
            tier_source: TierSource::Title { category_codec },
            original_language: None,
        }
    }

    #[test]
    fn codeless_music_title_classifies_on_indexer_category() {
        // A real music release the indexer already
        // category-filtered to lossless (TPB cat 104) but whose title names no
        // codec (`Nine Inch Nails - Ghosts I-IV (2008)`) parses to no tier.
        // With the indexer's lossless category supplied
        // it must classify on FLAC and survive.
        let codeless = parsed(None, None); // no source, resolution, or codec
        let scored = score(
            &codeless,
            &music_profile(),
            &music_signals(Some(AudioCodec::Flac)),
        );
        assert!(
            !scored.is_disqualified(),
            "a codec-less lossless music release must classify on its indexer \
             category, not the disqualification cliff: {scored:?}",
        );
    }

    #[test]
    fn codeless_release_without_category_hint_stays_unknown() {
        // The fallback is opt-in: a codec-less title with NO audio-category hint
        // (a non-music search, or an indexer that reported no music category)
        // must still score Unknown → disqualified, so video searches are
        // unaffected.
        let codeless = parsed(None, None);
        let scored = score(&codeless, &music_profile(), &music_signals(None));
        assert!(
            scored.is_disqualified(),
            "without a category hint a codec-less release stays at the cliff: {scored:?}",
        );
    }

    #[test]
    fn a_music_title_naming_a_format_the_import_refuses_is_refused_in_a_lossless_category() {
        for title in [
            "Talvin Singh - Ha (2001) [APE]",
            "Talvin Singh - Ha (2001) [WavPack]",
            "Talvin Singh - Ha (2001) [WV]",
            "Talvin Singh - Ha (2001) [DSD]",
            "Talvin Singh - Ha (2001) [DSF]",
            "Talvin Singh - Ha (2001) [AIFF]",
            "Talvin Singh - Ha (2001) (APE, image+cue)",
        ] {
            let parsed = cider_parser::parse(title);
            let scored = score(
                &parsed,
                &music_profile(),
                &music_signals(Some(AudioCodec::Flac)),
            );
            assert!(
                scored.is_disqualified(),
                "{title} downloads files the import refuses, whatever its category: {scored:?}",
            );
            assert_eq!(
                None,
                unmatched_reason(
                    &parsed,
                    &scored,
                    TierSource::Title {
                        category_codec: Some(AudioCodec::Flac)
                    }
                ),
                "{title} is a policy drop, not a parser gap",
            );
        }
    }

    #[test]
    fn a_dsd_to_flac_conversion_ranks_as_flac_and_a_dsd_only_title_stays_refused() {
        let converted = score(
            &cider_parser::parse("Miles Davis - Kind of Blue (1959) [DSD128 to FLAC 24-352.8]"),
            &music_profile(),
            &music_signals(None),
        );
        let dsd_only = score(
            &cider_parser::parse("Miles Davis - Kind of Blue (1959) [DSD128]"),
            &music_profile(),
            &music_signals(Some(AudioCodec::Flac)),
        );
        assert_eq!(
            (false, true),
            (converted.is_disqualified(), dsd_only.is_disqualified()),
            "a FLAC copy converted from DSD is FLAC; a DSD copy is refused: {converted:?} {dsd_only:?}",
        );
    }

    #[test]
    fn a_soulseek_folder_ranks_on_its_files_not_its_name() {
        let named_flac = cider_parser::parse("Mezzanine (1998) [FLAC]");
        let scored = score(
            &named_flac,
            &music_profile(),
            &ReleaseSignals {
                tier_source: TierSource::Files(QualityTier::Mp3_V0),
                ..music_signals(None)
            },
        );
        assert!(
            scored.is_disqualified(),
            "a folder named FLAC holding MP3 V0 files is V0, which the profile refuses: {scored:?}",
        );
    }

    #[test]
    fn mp3_v0_is_a_last_resort_below_every_other_allowed_tier() {
        let profile = QualityProfile {
            allowed: BTreeSet::from([QualityTier::Flac, QualityTier::Mp3_320, QualityTier::Mp3_V0]),
            preferred_order: vec![QualityTier::Flac, QualityTier::Mp3_320, QualityTier::Mp3_V0],
            ..music_profile()
        };
        let mp3_320 = score(
            &parsed(None, None),
            &profile,
            &ReleaseSignals {
                seeders: Some(0),
                ..music_signals(Some(AudioCodec::Mp3))
            },
        );
        let v0 = score(
            &cider_parser::parse("Artist - Album VBR"),
            &profile,
            &ReleaseSignals {
                seeders: Some(9_999),
                ..music_signals(Some(AudioCodec::Mp3))
            },
        );
        assert!(
            !v0.is_disqualified(),
            "an MP3 V0 copy is accepted when it is all there is: {v0:?}",
        );
        assert!(
            v0.total < mp3_320.total,
            "a well-seeded MP3 V0 copy never outranks an allowed MP3-320 one: {v0:?} vs {mp3_320:?}",
        );
    }

    #[test]
    fn parsed_codec_wins_over_indexer_category_hint() {
        // A title that DOES name a codec classifies on that codec; the category
        // hint is consulted only on the Unknown fallthrough, so a FLAC-tagged
        // title against an MP3-category hint still scores FLAC.
        let flac_title = audio(AudioCodec::Flac);
        let scored = score(
            &flac_title,
            &music_profile(),
            &music_signals(Some(AudioCodec::Mp3)),
        );
        let tier = scored.components.get(super::COMPONENT_TIER).copied();
        let expected = score(&flac_title, &music_profile(), &music_signals(None))
            .components
            .get(super::COMPONENT_TIER)
            .copied();
        assert_eq!(
            tier, expected,
            "a parsed FLAC codec must score the same with or without an MP3 hint",
        );
    }

    #[test]
    fn a_256kbps_title_in_an_mp3_category_ranks_below_a_320_one() {
        let profile = QualityProfile {
            allowed: BTreeSet::from([QualityTier::Flac, QualityTier::Mp3_320, QualityTier::Mp3_V0]),
            preferred_order: vec![QualityTier::Flac, QualityTier::Mp3_320, QualityTier::Mp3_V0],
            ..music_profile()
        };
        let mp3_category = TierSource::Title {
            category_codec: Some(AudioCodec::Mp3),
        };
        let rate_256 = cider_parser::parse("Enter Shikari - Common Dreads [2009] [256kbps]");
        let rate_320 = cider_parser::parse("Enter Shikari - Common Dreads [2009] [320kbps]");
        let tier_component = |parsed: &ParsedRelease| {
            score(
                parsed,
                &profile,
                &ReleaseSignals {
                    tier_source: mp3_category,
                    ..music_signals(None)
                },
            )
            .components
            .get(super::COMPONENT_TIER)
            .copied()
        };
        assert_eq!(
            (Some(QualityTier::Mp3_V0), Some(QualityTier::Mp3_320)),
            (
                release_tier(&rate_256, mp3_category),
                release_tier(&rate_320, mp3_category),
            ),
            "a title stating 256 kbps is the V0 rung, one stating 320 the 320 rung",
        );
        assert!(
            tier_component(&rate_256) < tier_component(&rate_320),
            "the 256 kbps copy ranks below the 320 one: {:?} vs {:?}",
            tier_component(&rate_256),
            tier_component(&rate_320),
        );
    }

    #[test]
    fn a_web_title_in_a_music_category_reads_its_own_codec_and_rate() {
        let mp3_category = TierSource::Title {
            category_codec: Some(AudioCodec::Mp3),
        };
        let lossless_category = TierSource::Title {
            category_codec: Some(AudioCodec::Flac),
        };
        let no_category = TierSource::Title {
            category_codec: None,
        };
        let web_flac = cider_parser::parse("Session Victim.The Disconnect.2026.WEB.FLAC");
        assert_eq!(
            [
                Some(QualityTier::Mp3_V0),
                Some(QualityTier::Flac),
                None,
                Some(QualityTier::Unknown),
            ],
            [
                release_tier(
                    &cider_parser::parse(
                        "6th Borough Project - Find Your Rhythm - 2017 (WEB - MP3 - V0)"
                    ),
                    mp3_category,
                ),
                release_tier(&web_flac, mp3_category),
                release_tier(
                    &cider_parser::parse("Album (2001) [WEB, APE]"),
                    lossless_category
                ),
                release_tier(&web_flac, no_category),
            ],
            "a WEB title in a music category ranks on the codec and rate it names, and on no \
             tier when that codec is one cider never imports; outside one it has no tier",
        );
    }

    #[test]
    fn score_is_deterministic() {
        let p = profile();
        let groups = vec!["FLUX".to_owned()];
        let r = parsed(Some(Source::WebDl), Some(Resolution::R1080p));
        let first = score(&r, &p, &signals(Some(42), &groups));
        let second = score(&r, &p, &signals(Some(42), &groups));
        assert_eq!(first, second);
    }

    #[test]
    fn disallowed_tier_never_outranks_allowed() {
        let p = profile();
        let no_groups: Vec<String> = Vec::new();
        let allowed = parsed(Some(Source::WebDl), Some(Resolution::R720p));
        let disallowed = parsed(Some(Source::WebDl), Some(Resolution::R2160p));
        let allowed_score = score(&allowed, &p, &signals(None, &no_groups));
        let disallowed_score = score(&disallowed, &p, &signals(Some(9999), &["FLUX".to_owned()]));
        assert!(
            disallowed_score.total < allowed_score.total,
            "a disallowed 2160p with max seeders + preferred group must lose to an allowed 720p",
        );
    }

    #[test]
    fn allowed_but_unranked_tier_clears_the_disallowed_cliff() {
        // `allowed` lists WebDl1080p but `preferred_order` omits it: the tier
        // is eligible yet unranked. It must score above a disallowed tier and
        // below an explicitly-preferred allowed tier — never at the cliff.
        let p = QualityProfile {
            name: "loose".to_owned(),
            media_type: MediaType::Movies,
            allowed: BTreeSet::from([QualityTier::WebDl720p, QualityTier::WebDl1080p]),
            preferred_order: vec![QualityTier::WebDl720p],
            upgrade_allowed: true,
            cutoff: QualityTier::WebDl720p,
            language: ProfileLanguage::Any,
        };
        let no_groups: Vec<String> = Vec::new();
        let unranked_allowed = score(
            &parsed(Some(Source::WebDl), Some(Resolution::R1080p)),
            &p,
            &signals(None, &no_groups),
        );
        let disallowed = score(
            &parsed(Some(Source::BluRay), Some(Resolution::R2160p)),
            &p,
            &signals(Some(9999), &no_groups),
        );
        let ranked_allowed = score(
            &parsed(Some(Source::WebDl), Some(Resolution::R720p)),
            &p,
            &signals(None, &no_groups),
        );
        assert!(unranked_allowed.total > 0);
        assert!(unranked_allowed.total > disallowed.total);
        assert!(unranked_allowed.total < ranked_allowed.total);
    }

    #[test]
    fn an_unlisted_allowed_tier_ranks_just_past_the_distinct_listed_tiers() {
        let p = QualityProfile {
            name: "repeats".to_owned(),
            media_type: MediaType::Movies,
            allowed: BTreeSet::from([
                QualityTier::WebDl720p,
                QualityTier::WebDl1080p,
                QualityTier::BluRay1080p,
            ]),
            preferred_order: vec![
                QualityTier::BluRay1080p,
                QualityTier::BluRay1080p,
                QualityTier::WebDl720p,
            ],
            upgrade_allowed: true,
            cutoff: QualityTier::BluRay1080p,
            language: ProfileLanguage::Any,
        };
        let no_groups: Vec<String> = Vec::new();
        let tier_of = |source, resolution| {
            score(
                &parsed(Some(source), Some(resolution)),
                &p,
                &signals(None, &no_groups),
            )
            .components
            .get(super::COMPONENT_TIER)
            .copied()
        };
        assert_eq!(
            [Some(1_000), Some(990), Some(980)],
            [
                tier_of(Source::BluRay, Resolution::R1080p),
                tier_of(Source::WebDl, Resolution::R720p),
                tier_of(Source::WebDl, Resolution::R1080p),
            ],
            "a tier ranks by the distinct allowed tiers ahead of it, an unlisted one just past them all",
        );
    }

    #[test]
    fn preferred_tier_outranks_later_allowed_tier() {
        let p = profile();
        let no_groups: Vec<String> = Vec::new();
        let best = score(
            &parsed(Some(Source::BluRay), Some(Resolution::R1080p)),
            &p,
            &signals(None, &no_groups),
        );
        let lower = score(
            &parsed(Some(Source::WebDl), Some(Resolution::R720p)),
            &p,
            &signals(None, &no_groups),
        );
        assert!(best.total > lower.total);
    }

    #[test]
    fn total_equals_component_sum() {
        let p = profile();
        let groups = vec!["FLUX".to_owned()];
        let mut r = parsed(Some(Source::WebDl), Some(Resolution::R1080p));
        r.release_group = Some("FLUX".to_owned());
        let scored: MatchScore = score(&r, &p, &signals(Some(150), &groups));
        let sum: i32 = scored.components.values().sum();
        assert_eq!(sum, scored.total);
        assert_eq!(
            Some(&0),
            scored.components.get(COMPONENT_LANGUAGE),
            "the language component is always present, and 0 when it admits",
        );
    }

    #[test]
    fn a_soulseek_candidate_scores_seeders_and_age_as_a_torrent_does() {
        let now = "2026-05-29T00:00:00Z".parse::<Timestamp>().unwrap();
        let folder = ParsedRelease::default();
        let scored = |seeders: Option<u32>, days_old: i64| {
            let signals = ReleaseSignals {
                protocol: ReleaseProtocol::Soulseek,
                seeders,
                published_at: now - SignedDuration::from_hours(24 * days_old),
                ..music_signals(Some(AudioCodec::Flac))
            };
            score(&folder, &music_profile(), &signals)
                .components
                .into_iter()
                .collect::<Vec<_>>()
        };

        let got = [scored(None, 0), scored(None, 60), scored(Some(150), 60)];
        assert_eq!(
            [
                vec![
                    ("age", 0),
                    ("disc_or_3d", 0),
                    ("group", 0),
                    ("language", 0),
                    ("prerelease", 0),
                    ("promo", 0),
                    ("seeders", 0),
                    ("source", 0),
                    ("tier", 1000),
                ],
                vec![
                    ("age", -15),
                    ("disc_or_3d", 0),
                    ("group", 0),
                    ("language", 0),
                    ("prerelease", 0),
                    ("promo", 0),
                    ("seeders", 0),
                    ("source", 0),
                    ("tier", 1000),
                ],
                vec![
                    ("age", 0),
                    ("disc_or_3d", 0),
                    ("group", 0),
                    ("language", 0),
                    ("prerelease", 0),
                    ("promo", 0),
                    ("seeders", 20),
                    ("source", 0),
                    ("tier", 1000),
                ],
            ],
            got,
            "a Soulseek candidate scores seeders and age as a torrent does",
        );
    }

    fn usenet_signals(days_old: i64) -> ReleaseSignals<'static> {
        let fresh = signals(None, &[]);
        ReleaseSignals {
            protocol: ReleaseProtocol::Usenet,
            published_at: fresh.now - SignedDuration::from_hours(24 * days_old),
            ..fresh
        }
    }

    #[test]
    fn a_usenet_release_scores_availability_in_place_of_seeders() {
        let web = parsed(Some(Source::WebDl), Some(Resolution::R1080p));

        let components = score(&web, &profile(), &usenet_signals(0)).components;

        assert_eq!(
            (Some(&20), None),
            (components.get("availability"), components.get("seeders")),
            "a Usenet release weighs availability at the top seeder bucket and has no seeders entry",
        );
    }

    #[test]
    fn an_old_usenet_release_takes_no_age_penalty() {
        let web = parsed(Some(Source::WebDl), Some(Resolution::R1080p));

        let fresh = score(&web, &profile(), &usenet_signals(0));
        let old = score(&web, &profile(), &usenet_signals(400));

        assert_eq!(
            (Some(&0), fresh.total),
            (old.components.get("age"), old.total),
            "a Usenet release's age is retention, never a penalty",
        );
    }

    #[test]
    fn the_component_sum_still_equals_the_total() {
        let web = parsed(Some(Source::WebDl), Some(Resolution::R1080p));

        let scored = score(&web, &profile(), &usenet_signals(400));

        assert_eq!(
            scored.components.values().sum::<i32>(),
            scored.total,
            "a Usenet release's total is the sum of its components",
        );
    }

    #[test]
    fn seeder_buckets_step_up() {
        let p = profile();
        let no_groups: Vec<String> = Vec::new();
        let r = parsed(Some(Source::WebDl), Some(Resolution::R1080p));
        let none = score(&r, &p, &signals(None, &no_groups)).total;
        let low = score(&r, &p, &signals(Some(5), &no_groups)).total;
        let mid = score(&r, &p, &signals(Some(50), &no_groups)).total;
        let high = score(&r, &p, &signals(Some(500), &no_groups)).total;
        assert!(none < low && low < mid && mid < high);
    }

    #[test]
    fn stale_release_takes_age_penalty() {
        let p = profile();
        let no_groups: Vec<String> = Vec::new();
        let now = "2026-05-29T00:00:00Z".parse::<Timestamp>().unwrap();
        let r = parsed(Some(Source::WebDl), Some(Resolution::R1080p));
        let fresh = score(
            &r,
            &p,
            &ReleaseSignals {
                title: NEUTRAL_TITLE,
                marker_scope: MarkerScope::past_title(""),
                protocol: ReleaseProtocol::Torrent,
                seeders: None,
                published_at: now,
                now,
                preferred_groups: &no_groups,
                before_home_release: false,
                tier_source: TierSource::Title {
                    category_codec: None,
                },
                original_language: None,
            },
        );
        let stale = score(
            &r,
            &p,
            &ReleaseSignals {
                title: NEUTRAL_TITLE,
                marker_scope: MarkerScope::past_title(""),
                protocol: ReleaseProtocol::Torrent,
                seeders: None,
                published_at: now - SignedDuration::from_hours(24 * 60),
                now,
                preferred_groups: &no_groups,
                before_home_release: false,
                tier_source: TierSource::Title {
                    category_codec: None,
                },
                original_language: None,
            },
        );
        assert!(stale.total < fresh.total);
    }

    #[test]
    fn an_old_well_seeded_torrent_outranks_a_fresh_less_seeded_one() {
        let no_groups: Vec<String> = Vec::new();
        let web = parsed(Some(Source::WebDl), Some(Resolution::R1080p));
        let fresh = signals(Some(15), &no_groups);
        let old = ReleaseSignals {
            seeders: Some(150),
            published_at: fresh.now - SignedDuration::from_hours(24 * 400),
            ..signals(Some(150), &no_groups)
        };

        let fresh_score = score(&web, &profile(), &fresh);
        let old_score = score(&web, &profile(), &old);

        assert_eq!(
            (Some(&0), true),
            (
                old_score.components.get("age"),
                fresh_score.total < old_score.total
            ),
            "with its seeders known, a torrent's age costs it nothing",
        );
    }

    #[test]
    fn preferred_group_earns_bonus() {
        let p = profile();
        let groups = vec!["FLUX".to_owned()];
        let no_groups: Vec<String> = Vec::new();
        let mut r = parsed(Some(Source::WebDl), Some(Resolution::R1080p));
        r.release_group = Some("FLUX".to_owned());
        let with_bonus = score(&r, &p, &signals(None, &groups)).total;
        let without = score(&r, &p, &signals(None, &no_groups)).total;
        assert!(with_bonus > without);
    }

    fn odyssey() -> TargetTitles {
        TargetTitles::new(["The Odyssey"])
    }

    // Signals whose only non-neutral element is the release title, so a score taken through them isolates the promo cliff.
    fn titled_signals<'a>(title: &'a str, scope: MarkerScope<'a>) -> ReleaseSignals<'a> {
        let now = "2026-05-29T00:00:00Z".parse::<Timestamp>().unwrap();
        ReleaseSignals {
            title,
            marker_scope: scope,
            protocol: ReleaseProtocol::Torrent,
            seeders: Some(50),
            published_at: now,
            now,
            preferred_groups: &[],
            before_home_release: false,
            tier_source: TierSource::Title {
                category_codec: None,
            },
            original_language: None,
        }
    }

    #[test]
    fn the_odyssey_making_of_is_disqualified_as_promo_content() {
        // The incident release: correctly labelled companion content that
        // parsed to the profile cutoff and outranked every real candidate.
        let scored = score(
            &parsed(Some(Source::WebRip), Some(Resolution::R1080p)),
            &profile(),
            &titled_signals(
                "The Odyssey The Making Of An Epic (2026) 1080p WEBRip 5.1-LAMA",
                MarkerScope::for_search(&odyssey(), ""),
            ),
        );
        assert!(
            scored.is_disqualified(),
            "a making-of release must never be grabbable for the feature"
        );
    }

    #[test]
    fn a_feature_release_is_not_disqualified_by_the_promo_cliff() {
        let scored = score(
            &parsed(Some(Source::WebRip), Some(Resolution::R1080p)),
            &profile(),
            &titled_signals(
                "The Odyssey (2026) 1080p WEBRip 5.1-LAMA",
                MarkerScope::for_search(&odyssey(), ""),
            ),
        );
        assert!(
            !scored.is_disqualified(),
            "the feature itself must stay grabbable"
        );
    }

    // Read alone rather than through `is_disqualified`, which the tier cliff also trips.
    fn promo_of(title: &str, targets: &[&str]) -> i32 {
        let parsed = cider_parser::parse(title);
        let owned = TargetTitles::new(targets);
        let run = cider_parser::title_of(title, &parsed);
        let scope = MarkerScope::for_search(&owned, &run);
        score(&parsed, &profile(), &titled_signals(title, scope))
            .components
            .get(COMPONENT_PROMO)
            .copied()
            .unwrap_or_default()
    }

    #[test]
    fn a_real_title_owning_a_marker_word_survives_the_promo_cliff() {
        // Each of these carries a marker word inside its own title run.
        for title in [
            "The Interview 2014 1080p BluRay x264-SPARKS",
            "Trailer Park Boys S01E03 1080p WEB-DL",
            "Various Artists - Interviews 2020 FLAC",
            "Extras 2005 1080p WEB-DL",
            "Interview With The Vampire 1994 1080p BluRay",
        ] {
            assert_eq!(
                0,
                promo_of(title, &[]),
                "expected {title} to survive the cliff"
            );
        }
    }

    #[test]
    fn a_marker_past_the_title_run_still_fires_the_cliff() {
        for title in [
            "Movie.2014.TRAILER.1080p",
            "Some Movie 2026 Featurette",
            "The Odyssey The Making Of An Epic 2026 1080p",
            "Artist - Album 2020 FLAC Interview",
            "Show S01E03 1080p WEB Bloopers",
        ] {
            assert_eq!(
                WEIGHT_PROMO_DISQUALIFIED,
                promo_of(title, &[]),
                "expected {title} to fire the cliff"
            );
        }
    }

    #[test]
    fn a_target_title_reaches_a_marker_the_tag_region_rule_cannot() {
        // `Moana 2 Trailer 2026` hides its marker inside the run before the
        // year, out of a target-less caller's reach; the searched title is what
        // tells the promo reel from a feature actually called that.
        let title = "Moana.2.Trailer.2026.1080p.WEB";
        assert_eq!(WEIGHT_PROMO_DISQUALIFIED, promo_of(title, &["Moana 2"]));
        assert_eq!(0, promo_of(title, &[]));
        // The `official …` phrase form needs no target: a phrase marker fires
        // wherever it appears, including inside a title run.
        assert_eq!(
            WEIGHT_PROMO_DISQUALIFIED,
            promo_of("Moana.2.Official.Trailer.2026.1080p.WEB", &[])
        );
    }

    #[test]
    fn a_targeted_search_keeps_a_release_named_after_its_own_target() {
        for (target, title) in [
            (
                "The Interview",
                "The Interview 2014 1080p BluRay x264-SPARKS",
            ),
            ("Trailer Park Boys", "Trailer Park Boys S01E03 1080p WEB-DL"),
            (
                "Various Artists Interviews",
                "Various Artists - Interviews 2020 FLAC",
            ),
        ] {
            assert_eq!(
                0,
                promo_of(title, &[target]),
                "expected {title} to survive a search for {target}"
            );
        }
    }

    #[test]
    fn an_episode_title_is_part_of_its_own_targets_exemption_set() {
        // The series title alone is not enough: a TV release name carries the
        // EPISODE title too, and with only "Show" exempt the cliff reads the
        // episode's own words as a companion-content tag and drops it.
        let title = "Show.S01E03.The.Trailer.Park.1080p.WEB";
        assert_eq!(
            WEIGHT_PROMO_DISQUALIFIED,
            promo_of(title, &["Show"]),
            "the series title alone cannot place the episode's words"
        );
        assert_eq!(
            0,
            promo_of(title, &["Show", "The Trailer Park"]),
            "the wanted episode's title places them"
        );
        // A genuine promo suffix on the same episode still cliffs: the exemption
        // is per token, and `Bloopers` belongs to neither title.
        assert_eq!(
            WEIGHT_PROMO_DISQUALIFIED,
            promo_of(
                "Show.S01E03.The.Trailer.Park.1080p.WEB.Bloopers",
                &["Show", "The Trailer Park"]
            )
        );
    }

    #[test]
    fn a_promo_drop_is_reported_as_its_own_unmatched_reason() {
        // The cliff is the one drop decided by wording, so it must be visible
        // rather than suppressed as a healthy policy rejection.
        let title = "Some Movie 2026 1080p WEB-DL Trailer";
        let p = cider_parser::parse(title);
        let run = cider_parser::title_of(title, &p);
        let scored = score(
            &p,
            &profile(),
            &titled_signals(title, MarkerScope::past_title(&run)),
        );
        assert!(scored.is_disqualified());
        assert_eq!(
            Some(UnmatchedReason::PromoContent),
            unmatched_reason(
                &p,
                &scored,
                TierSource::Title {
                    category_codec: None
                }
            )
        );
    }

    fn before_home_release_signals(preferred_groups: &[String]) -> ReleaseSignals<'_> {
        let now = "2026-05-29T00:00:00Z".parse::<Timestamp>().unwrap();
        ReleaseSignals {
            title: NEUTRAL_TITLE,
            marker_scope: MarkerScope::past_title(""),
            protocol: ReleaseProtocol::Torrent,
            seeders: Some(9_999),
            published_at: now,
            now,
            preferred_groups,
            before_home_release: true,
            tier_source: TierSource::Title {
                category_codec: None,
            },
            original_language: None,
        }
    }

    #[test]
    fn exactly_the_prerelease_sources_are_refused_before_the_home_release() {
        // A profile admitting every SD tier, so the tier cliff stays silent and the
        // prerelease component alone is read.
        let p = QualityProfile {
            name: "any".to_owned(),
            media_type: MediaType::Movies,
            allowed: BTreeSet::from([QualityTier::Sdtv, QualityTier::WebDl1080p]),
            preferred_order: vec![QualityTier::WebDl1080p, QualityTier::Sdtv],
            upgrade_allowed: true,
            cutoff: QualityTier::WebDl1080p,
            language: ProfileLanguage::Any,
        };
        let no_groups: Vec<String> = Vec::new();
        let prerelease = |source: Source, signals: &ReleaseSignals<'_>| {
            score(&parsed(Some(source), Some(Resolution::R480p)), &p, signals)
                .components
                .get(super::COMPONENT_PRERELEASE)
                .copied()
        };
        let cliff = Some(super::WEIGHT_PRERELEASE_DISQUALIFIED);
        let table = [
            (Source::Cam, cliff),
            (Source::Telesync, cliff),
            (Source::Telecine, cliff),
            (Source::Workprint, cliff),
            (Source::DvdScr, Some(0)),
            (Source::Dvd, Some(0)),
            (Source::DvdRip, Some(0)),
            (Source::Hdtv, Some(0)),
            (Source::Pdtv, Some(0)),
            (Source::Sdtv, Some(0)),
            (Source::WebDl, Some(0)),
            (Source::WebRip, Some(0)),
            (Source::BluRay, Some(0)),
            (Source::BluRayRemux, Some(0)),
            (Source::BrRip, Some(0)),
            (Source::BdRip, Some(0)),
        ];
        assert_eq!(
            table.to_vec(),
            table
                .iter()
                .map(|(source, _)| (
                    *source,
                    prerelease(*source, &before_home_release_signals(&no_groups))
                ))
                .collect::<Vec<_>>(),
            "before the home release only cam, telesync, telecine and workprint are refused",
        );
        assert_eq!(
            table.map(|(source, _)| (source, Some(0))).to_vec(),
            table
                .iter()
                .map(|(source, _)| (*source, prerelease(*source, &signals(Some(10), &no_groups))))
                .collect::<Vec<_>>(),
            "once a home release is out no source is refused",
        );
    }

    #[test]
    fn disqualified_cam_never_outranks_a_kept_web_release() {
        let p = QualityProfile {
            name: "any".to_owned(),
            media_type: MediaType::Movies,
            allowed: BTreeSet::from([QualityTier::Sdtv, QualityTier::WebDl1080p]),
            preferred_order: vec![QualityTier::WebDl1080p, QualityTier::Sdtv],
            upgrade_allowed: true,
            cutoff: QualityTier::WebDl1080p,
            language: ProfileLanguage::Any,
        };
        let no_groups: Vec<String> = Vec::new();
        let cam = score(
            &parsed(Some(Source::Cam), Some(Resolution::R480p)),
            &p,
            &before_home_release_signals(&no_groups),
        );
        let web = score(
            &parsed(Some(Source::WebDl), Some(Resolution::R1080p)),
            &p,
            &before_home_release_signals(&no_groups),
        );
        assert!(cam.total < web.total);
    }

    #[test]
    fn tier_disallowed_release_reports_as_disqualified() {
        // The disallowed-tier cliff must also satisfy `is_disqualified` so the
        // targeted search filters it, not just the prerelease cliff.
        let p = profile();
        let no_groups: Vec<String> = Vec::new();
        let scored = score(
            &parsed(Some(Source::WebDl), Some(Resolution::R2160p)),
            &p,
            &signals(None, &no_groups),
        );
        assert!(scored.is_disqualified());
    }

    #[test]
    fn allowed_release_is_not_disqualified() {
        let p = profile();
        let no_groups: Vec<String> = Vec::new();
        let scored = score(
            &parsed(Some(Source::WebDl), Some(Resolution::R1080p)),
            &p,
            &signals(None, &no_groups),
        );
        assert!(!scored.is_disqualified());
    }

    #[test]
    fn unmatched_reason_flags_a_fully_unparsed_dropped_release() {
        // A title yielding no source, resolution, or codec scores Unknown → the
        // tier cliff → disqualified. It is the strongest parser-gap signal.
        let no_groups: Vec<String> = Vec::new();
        let title = parsed(None, None);
        let scored = score(&title, &profile(), &signals(None, &no_groups));
        assert_eq!(
            Some(UnmatchedReason::Unparsed),
            unmatched_reason(
                &title,
                &scored,
                TierSource::Title {
                    category_codec: None
                }
            ),
        );
    }

    #[test]
    fn unmatched_reason_flags_a_partial_parse_as_unrecognized() {
        // A source parsed but no usable resolution (576p has no rung) scores
        // Unknown → disqualified; the parser saw *something*, so the softer
        // `UnrecognizedQuality` reason applies.
        let no_groups: Vec<String> = Vec::new();
        let title = parsed(Some(Source::WebDl), Some(Resolution::R576p));
        let scored = score(&title, &profile(), &signals(None, &no_groups));
        assert_eq!(
            Some(UnmatchedReason::UnrecognizedQuality),
            unmatched_reason(
                &title,
                &scored,
                TierSource::Title {
                    category_codec: None
                }
            ),
        );
    }

    #[test]
    fn unmatched_reason_none_for_a_classified_but_disallowed_tier() {
        // A recognised tier the profile simply excludes is a HEALTHY quality-policy
        // drop, never a parser gap — the profile allows 1080p/720p, not 2160p.
        let no_groups: Vec<String> = Vec::new();
        let title = parsed(Some(Source::WebDl), Some(Resolution::R2160p));
        let scored = score(&title, &profile(), &signals(None, &no_groups));
        assert!(scored.is_disqualified(), "the 2160p tier is disallowed");
        assert_eq!(
            None,
            unmatched_reason(
                &title,
                &scored,
                TierSource::Title {
                    category_codec: None
                }
            )
        );
    }

    #[test]
    fn unmatched_reason_none_for_a_kept_release() {
        let no_groups: Vec<String> = Vec::new();
        let title = parsed(Some(Source::WebDl), Some(Resolution::R1080p));
        let scored = score(&title, &profile(), &signals(None, &no_groups));
        assert_eq!(
            None,
            unmatched_reason(
                &title,
                &scored,
                TierSource::Title {
                    category_codec: None
                }
            )
        );
    }

    #[test]
    fn sourceless_1080p_is_a_silent_policy_drop_not_an_unrecognized_quality() {
        // A sourceless 1080p
        // release resolves to
        // the real `UnknownSource1080p` tier. Under the default `profile()`
        // (which does NOT list it) it is STILL dropped — but as a SILENT
        // policy drop (`unmatched_reason` is `None`).
        let no_groups: Vec<String> = Vec::new();
        let title = parsed(None, Some(Resolution::R1080p));
        let scored = score(&title, &profile(), &signals(None, &no_groups));
        assert!(
            scored.is_disqualified(),
            "the default profile does not allow the resolution-only tier",
        );
        assert_eq!(
            None,
            unmatched_reason(
                &title,
                &scored,
                TierSource::Title {
                    category_codec: None
                }
            ),
            "a recognised-but-disallowed tier is a healthy policy drop, not a parser gap",
        );
    }

    #[test]
    fn sourceless_1080p_is_kept_by_a_profile_that_opts_into_the_tier() {
        // The opt-in half: a profile that lists `UnknownSource1080p` in its
        // allowed set grabs the sourceless 1080p release instead of dropping it.
        let opted_in = QualityProfile {
            name: "opt-in".to_owned(),
            media_type: MediaType::Movies,
            allowed: BTreeSet::from([QualityTier::UnknownSource1080p, QualityTier::WebDl1080p]),
            preferred_order: vec![QualityTier::WebDl1080p, QualityTier::UnknownSource1080p],
            upgrade_allowed: true,
            cutoff: QualityTier::WebDl1080p,
            language: ProfileLanguage::Any,
        };
        let no_groups: Vec<String> = Vec::new();
        let title = parsed(None, Some(Resolution::R1080p));
        let scored = score(&title, &opted_in, &signals(Some(20), &no_groups));
        assert!(
            !scored.is_disqualified(),
            "an opted-in profile keeps the resolution-only release: {scored:?}",
        );
    }

    #[test]
    fn unmatched_reason_none_for_a_prerelease_cam_drop() {
        // A cam dropped because no home release is out is a HEALTHY policy
        // rejection: the tier (Sdtv) is allowed and only the prerelease cliff fires.
        let p = QualityProfile {
            name: "any".to_owned(),
            media_type: MediaType::Movies,
            allowed: BTreeSet::from([QualityTier::Sdtv, QualityTier::WebDl1080p]),
            preferred_order: vec![QualityTier::WebDl1080p, QualityTier::Sdtv],
            upgrade_allowed: true,
            cutoff: QualityTier::WebDl1080p,
            language: ProfileLanguage::Any,
        };
        let no_groups: Vec<String> = Vec::new();
        let title = parsed(Some(Source::Cam), Some(Resolution::R480p));
        let scored = score(&title, &p, &before_home_release_signals(&no_groups));
        assert!(scored.is_disqualified(), "the prerelease cliff fires");
        assert_eq!(
            None,
            unmatched_reason(
                &title,
                &scored,
                TierSource::Title {
                    category_codec: None
                }
            )
        );
    }

    #[test]
    fn unmatched_reason_none_for_a_music_release_rescued_by_category() {
        // A codec-less lossless music release is rescued onto FLAC by its indexer
        // category, so it is kept — not disqualified, hence not unmatched.
        let codeless = parsed(None, None);
        let scored = score(
            &codeless,
            &music_profile(),
            &music_signals(Some(AudioCodec::Flac)),
        );
        assert_eq!(
            None,
            unmatched_reason(
                &codeless,
                &scored,
                TierSource::Title {
                    category_codec: Some(AudioCodec::Flac)
                }
            ),
        );
    }

    #[test]
    fn the_production_italian_release_is_refused_for_an_english_original_film() {
        let en = code("en");
        let scored = scored_title(BASTILLE_ITALIAN, &english(), Some(&en));
        assert!(
            scored.score.is_disqualified(),
            "the Italian-only release is disqualified under English: {:?}",
            scored.score,
        );
        assert_eq!(
            Some(&WEIGHT_LANGUAGE_REFUSED),
            scored.score.components.get(COMPONENT_LANGUAGE),
            "the language cliff is what fired",
        );
        assert_eq!(
            Some(UnmatchedReason::WrongLanguage),
            unmatched_reason(
                &scored.parsed,
                &scored.score,
                TierSource::Title {
                    category_codec: None
                }
            ),
            "the refusal reports as wrong_language",
        );
    }

    #[test]
    fn untagged_and_english_tagged_releases_score_zero_on_language() {
        let en = code("en");
        for title in [
            "Bastille.Day.2016.1080p.WEBRip.x264-GRP",
            "Bastille.Day.2016.ITA.ENG.1080p.WEBRip.x264-GRP",
        ] {
            let scored = scored_title(title, &english(), Some(&en));
            assert_eq!(
                Some(&0),
                scored.score.components.get(COMPONENT_LANGUAGE),
                "{title} passes the language cliff under English",
            );
            assert!(
                !scored.score.is_disqualified(),
                "{title} stays a candidate under English",
            );
        }
    }

    #[test]
    fn the_original_language_tag_passes_only_when_the_original_is_known() {
        let ko = code("ko");
        assert_eq!(
            0,
            language_of(PARASITE_KOREAN, &english(), Some(&ko)),
            "a Korean original admits its KOREAN release",
        );
        assert_eq!(
            WEIGHT_LANGUAGE_REFUSED,
            language_of(PARASITE_KOREAN, &english(), None),
            "with the original unknown, only the profile language passes",
        );
    }

    #[test]
    fn a_multi_release_passes_the_language_cliff() {
        let en = code("en");
        assert_eq!(
            0,
            language_of(
                "Civil.War.2024.MULTi.VFF.1080p.BluRay.x264-Ulysse",
                &english(),
                Some(&en)
            ),
            "a MULTi release passes under English",
        );
    }

    #[test]
    fn a_dub_only_release_is_refused() {
        let en = code("en");
        assert_eq!(
            WEIGHT_LANGUAGE_REFUSED,
            language_of(UGLY_AMERICANS_DUB_ONLY, &english(), Some(&en)),
            "a release carrying only dubs is refused for an English original",
        );
    }

    #[test]
    fn an_unknown_original_still_admits_english_and_untagged_releases() {
        for title in [
            "Bastille.Day.2016.1080p.WEBRip.x264-GRP",
            "Bastille.Day.2016.ENG.1080p.WEBRip.x264-GRP",
        ] {
            assert_eq!(
                0,
                language_of(title, &english(), None),
                "{title} passes under English with the original unknown",
            );
        }
    }

    #[test]
    fn an_any_profile_never_fires_the_language_cliff() {
        let en = code("en");
        for original in [Some(&en), None] {
            let scored = scored_title(BASTILLE_ITALIAN, &profile(), original);
            assert_eq!(
                Some(&0),
                scored.score.components.get(COMPONENT_LANGUAGE),
                "an any profile admits the Italian release (original {original:?})",
            );
            assert!(
                !scored.score.is_disqualified(),
                "an any profile keeps the Italian release (original {original:?})",
            );
        }
    }

    #[test]
    fn title_words_do_not_fire_the_language_cliff() {
        let en = code("en");
        for title in [
            "The.Italian.Job.1969.1080p.BluRay.x264-GRP",
            "Russian.Doll.S01E01.1080p.WEB.H264-GRP",
            "The.French.Connection.1971.1080p.BluRay.x264-GRP",
            "The.French.Dispatch.2021.1080p.WEB-DL.DDP5.1.H.264-GRP",
            "The.Spanish.Prisoner.1997.720p.BluRay.x264-GRP",
            "German.Doctor.2013.1080p.BluRay.x264-GRP",
            "Chinese.Zodiac.2012.1080p.BluRay.x264-GRP",
            "The.Korean.War.Story.2010.720p.HDTV.x264-GRP",
        ] {
            assert_eq!(
                0,
                language_of(title, &english(), Some(&en)),
                "the language word in {title}'s own title is not a tag",
            );
        }
    }

    #[test]
    fn a_language_refusal_on_an_excluded_tier_stays_silent() {
        // The tier is a healthy policy drop on its own, so a 2160p Italian
        // release on an HD profile does not crowd the per-tick sample.
        let en = code("en");
        let scored = scored_title(
            "Bastille.Day.2016.ITALIAN.2160p.WEB-DL.x265-GRP",
            &english(),
            Some(&en),
        );
        assert_eq!(
            Some(&WEIGHT_LANGUAGE_REFUSED),
            scored.score.components.get(COMPONENT_LANGUAGE),
            "the language cliff fires beside the tier cliff",
        );
        assert_eq!(
            None,
            unmatched_reason(
                &scored.parsed,
                &scored.score,
                TierSource::Title {
                    category_codec: None
                }
            ),
            "a release the tier set also excludes reports nothing",
        );
    }

    #[test]
    fn a_promo_release_in_another_language_reports_promo() {
        let en = code("en");
        let scored = scored_title(
            "Some Movie 2026 ITALIAN 1080p WEB-DL Trailer",
            &english(),
            Some(&en),
        );
        assert_eq!(
            Some(&WEIGHT_LANGUAGE_REFUSED),
            scored.score.components.get(COMPONENT_LANGUAGE),
            "the language cliff fires beside the promo cliff",
        );
        assert_eq!(
            Some(UnmatchedReason::PromoContent),
            unmatched_reason(
                &scored.parsed,
                &scored.score,
                TierSource::Title {
                    category_codec: None
                }
            ),
            "the promo reason wins over the language reason",
        );
    }

    #[test]
    fn music_names_once_read_as_languages_are_unaffected() {
        // Music is safe because its profiles are `any`, not
        // because these names read nothing: three of them do.
        for title in MUSIC_NAMES_WITH_LANGUAGE_WORDS {
            let parsed = cider_parser::parse(title);
            let run = cider_parser::title_of(title, &parsed);
            let signals = ReleaseSignals {
                title,
                marker_scope: MarkerScope::past_title(&run),
                ..music_signals(Some(AudioCodec::Flac))
            };
            let scored = score(&parsed, &music_profile(), &signals);
            let others: i32 = scored
                .components
                .iter()
                .filter(|(component, _value)| **component != COMPONENT_LANGUAGE)
                .map(|(_component, value)| value)
                .sum();
            assert_eq!(
                Some(&0),
                scored.components.get(COMPONENT_LANGUAGE),
                "{title} passes the language cliff under the music profile",
            );
            assert_eq!(
                others, scored.total,
                "{title}'s total is the total without the language component",
            );
            assert!(
                !scored.is_disqualified(),
                "{title} stays a candidate under the music profile",
            );
            assert_eq!(
                None,
                unmatched_reason(
                    &parsed,
                    &scored,
                    TierSource::Title {
                        category_codec: Some(AudioCodec::Flac)
                    }
                ),
                "{title} reports no unmatched reason",
            );
        }
    }

    struct Scored {
        parsed: ParsedRelease,
        score: MatchScore,
    }

    fn english() -> QualityProfile {
        QualityProfile {
            language: ProfileLanguage::Only(Language::English),
            ..profile()
        }
    }

    fn code(value: &str) -> LanguageCode {
        LanguageCode::parse(value).expect("a two-letter code")
    }

    fn scored_title(
        title: &str,
        profile: &QualityProfile,
        original: Option<&LanguageCode>,
    ) -> Scored {
        let parsed = cider_parser::parse(title);
        let run = cider_parser::title_of(title, &parsed);
        let signals = ReleaseSignals {
            original_language: original,
            ..titled_signals(title, MarkerScope::past_title(&run))
        };
        let scored = score(&parsed, profile, &signals);
        Scored {
            parsed,
            score: scored,
        }
    }

    fn language_of(title: &str, profile: &QualityProfile, original: Option<&LanguageCode>) -> i32 {
        scored_title(title, profile, original)
            .score
            .components
            .get(COMPONENT_LANGUAGE)
            .copied()
            .expect("the language component is always present")
    }

    // Read alone rather than through `is_disqualified`, which the tier cliff also trips.
    fn disc_or_3d_of(title: &str, media_type: MediaType, targets: &[&str]) -> i32 {
        let parsed = cider_parser::parse(title);
        let owned = TargetTitles::new(targets);
        let run = cider_parser::title_of(title, &parsed);
        let profile = QualityProfile {
            media_type,
            ..profile()
        };
        score(
            &parsed,
            &profile,
            &titled_signals(title, MarkerScope::for_search(&owned, &run)),
        )
        .components
        .get(COMPONENT_DISC_OR_3D)
        .copied()
        .unwrap_or_default()
    }

    #[test]
    fn the_bd25_3d_disc_image_is_never_picked_though_its_tier_is_allowed() {
        let parsed = cider_parser::parse(FANTASTIC_BEASTS_BD25_3D);
        assert_eq!(
            QualityTier::BluRay1080p,
            parsed.quality_tier(),
            "the disc image ranks on an allowed tier"
        );
        let targets = TargetTitles::new([FANTASTIC_BEASTS]);
        let scored = score(
            &parsed,
            &profile(),
            &titled_signals(
                FANTASTIC_BEASTS_BD25_3D,
                MarkerScope::for_search(&targets, ""),
            ),
        );
        assert!(
            scored.is_disqualified(),
            "the disc image is disqualified: {scored:?}"
        );
    }

    #[test]
    fn a_disc_image_or_a_3d_copy_fires_the_cliff_for_movies_and_tv() {
        for (title, media_type, target) in [
            (
                FANTASTIC_BEASTS_BD25_3D,
                MediaType::Movies,
                FANTASTIC_BEASTS,
            ),
            (
                "Fantastic.Beasts.And.Where.To.Find.Them.2016.COMPLETE.BLURAY-COASTER",
                MediaType::Movies,
                FANTASTIC_BEASTS,
            ),
            (
                "Dune.Part.Two.2024.2160p.COMPLETE.UHD.BLURAY-SURCODE",
                MediaType::Movies,
                "Dune Part Two",
            ),
            (
                "Avatar.2009.1080p.BD50.AVC.DTS-HD.MA.5.1-GRP",
                MediaType::Movies,
                "Avatar",
            ),
            (
                "Avatar.2009.2160p.BD66.HEVC.TrueHD.7.1-GRP",
                MediaType::Movies,
                "Avatar",
            ),
            (
                "The.Matrix.1999.1080p.BluRay.AVC.BDMV-GRP",
                MediaType::Movies,
                "The Matrix",
            ),
            (
                "The.Matrix.1999.1080p.BluRay.iso",
                MediaType::Movies,
                "The Matrix",
            ),
            ("The Matrix (1999) [DVD9]", MediaType::Movies, "The Matrix"),
            (
                "Avatar.2009.1080p.BluRay.Half-SBS.x264-GRP.mkv",
                MediaType::Movies,
                "Avatar",
            ),
            (
                "Gravity.2013.1080p.BluRay.HSBS.x264-GRP",
                MediaType::Movies,
                "Gravity",
            ),
            (
                "Avatar.3D.2009.1080p.BluRay.x264-GRP",
                MediaType::Movies,
                "Avatar",
            ),
            (
                "Planet.Earth.S01E01.1080p.BluRay.3D.H-OU.x264-GRP",
                MediaType::Tv,
                "Planet Earth",
            ),
            (
                "Family Guy: Season Fifteen (DVD ISO)",
                MediaType::Tv,
                "Family Guy",
            ),
            (
                "The.Walking.Dead.S01.COMPLETE.BLURAY-GRP",
                MediaType::Tv,
                "The Walking Dead",
            ),
        ] {
            assert_eq!(
                WEIGHT_DISC_OR_3D_DISQUALIFIED,
                disc_or_3d_of(title, media_type, &[target]),
                "{title} searched for {target}",
            );
        }
    }

    #[test]
    fn a_free_text_search_reads_the_markers_past_the_title_run() {
        for title in [
            FANTASTIC_BEASTS_BD25_3D,
            "The.Matrix.1999.1080p.BluRay.iso",
            "Show.S01E03.1080p.BluRay.3D.HSBS.x264-GRP",
        ] {
            assert_eq!(
                WEIGHT_DISC_OR_3D_DISQUALIFIED,
                disc_or_3d_of(title, MediaType::Movies, &[]),
                "{title}",
            );
        }
    }

    #[test]
    fn a_remux_an_encode_or_a_title_owning_a_marker_word_is_kept() {
        for (title, target) in [
            (FANTASTIC_BEASTS_REMUX, FANTASTIC_BEASTS),
            ("Fight.Club.1999.1080p.BluRay.x264-SPARKS", "Fight Club"),
            ("ISO.2023.1080p.WEB-DL.x264-GRP", "ISO"),
            ("3D.Man.2021.1080p.BluRay.x264-GRP", "3D Man"),
            ("The.3D.Man.2021.1080p.BluRay.x264-GRP", "The 3D Man"),
            ("Isolation.2005.1080p.BluRay.x264-GRP", "Isolation"),
            (
                "3Dmark.Stories.2019.1080p.WEB-DL.x264-GRP",
                "3Dmark Stories",
            ),
            ("The.D3D.Tapes.2019.1080p.WEB-DL.x264-GRP", "The D3D Tapes"),
            ("Show.S01E01.720p.SBS.WEB-DL.AAC2.0.H.264-GRP", "Show"),
            ("Show.S01.COMPLETE.1080p.BluRay.x264-GRP", "Show"),
        ] {
            assert_eq!(
                (0, 0),
                (
                    disc_or_3d_of(title, MediaType::Movies, &[target]),
                    disc_or_3d_of(title, MediaType::Movies, &[]),
                ),
                "{title} searched for {target} and free-text",
            );
        }
    }

    #[test]
    fn a_disc_image_or_3d_drop_is_reported() {
        let parsed = cider_parser::parse(FANTASTIC_BEASTS_BD25_3D);
        let targets = TargetTitles::new([FANTASTIC_BEASTS]);
        let scored = score(
            &parsed,
            &profile(),
            &titled_signals(
                FANTASTIC_BEASTS_BD25_3D,
                MarkerScope::for_search(&targets, ""),
            ),
        );
        assert_eq!(
            Some(UnmatchedReason::DiscImageOr3d),
            unmatched_reason(
                &parsed,
                &scored,
                TierSource::Title {
                    category_codec: None
                }
            ),
        );
    }

    #[test]
    fn a_disc_image_the_tier_cliff_also_drops_stays_silent() {
        let web_only = QualityProfile {
            allowed: BTreeSet::from([QualityTier::WebDl1080p]),
            preferred_order: vec![QualityTier::WebDl1080p],
            cutoff: QualityTier::WebDl1080p,
            ..profile()
        };
        let targets = TargetTitles::new([FANTASTIC_BEASTS]);
        for (title, profile) in [
            (FANTASTIC_BEASTS_BD25_3D, web_only),
            (
                "Fantastic.Beasts.And.Where.To.Find.Them.2016.COMPLETE.BLURAY-COASTER",
                profile(),
            ),
        ] {
            let parsed = cider_parser::parse(title);
            let scored = score(
                &parsed,
                &profile,
                &titled_signals(title, MarkerScope::for_search(&targets, "")),
            );
            assert_eq!(
                None,
                unmatched_reason(
                    &parsed,
                    &scored,
                    TierSource::Title {
                        category_codec: None
                    }
                ),
                "{title}: a tier drop is a silent policy drop",
            );
        }
    }

    #[test]
    fn an_episode_title_owning_a_marker_word_is_kept() {
        let title = "Show.S01E03.The.ISO.Standard.1080p.WEB-DL.x264-GRP";
        assert_eq!(
            (0, 0),
            (
                disc_or_3d_of(title, MediaType::Tv, &["Show", "The ISO Standard"]),
                disc_or_3d_of(title, MediaType::Tv, &[]),
            ),
        );
    }

    #[test]
    fn a_music_search_is_never_read_for_disc_or_3d_markers() {
        for title in [
            "Kraftwerk - 3-D The Catalogue (2017) [FLAC]",
            "Pink Floyd - Animals (1977) [Blu-ray Audio ISO] FLAC",
            "Artist - Album (2020) WEB FLAC 3D",
        ] {
            assert_eq!(0, disc_or_3d_of(title, MediaType::Music, &[]), "{title}");
        }
    }
}
