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
mod test;
