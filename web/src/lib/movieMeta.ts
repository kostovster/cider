import type { MovieView, QualityProfileView } from "@/lib/api";
import { formatDayMonth, formatNearTime, SECS_PER_HOUR, SECS_PER_MINUTE } from "@/lib/format";
import { audioQualityLabel } from "@/lib/musicMeta";
import { AWAITED_RELEASE } from "@/lib/status/library";

/**
 * Quality tiers in the cider-core ladder order (worst → best). The wire values
 * are the `QualityTier` serde variant names; storage and the API persist them
 * verbatim, so the dropdown values must match exactly.
 */
export const QUALITY_TIERS = [
  "Unknown",
  "Sdtv",
  "WebDl480p",
  "BluRay480p",
  "UnknownSource720p",
  "WebDl720p",
  "BluRay720p",
  "UnknownSource1080p",
  "WebDl1080p",
  "BluRay1080p",
  "UnknownSource2160p",
  "WebDl2160p",
  "BluRay2160p",
] as const;

const QUALITY_TIER_LABELS: Record<string, string> = {
  Unknown: "Unknown",
  Sdtv: "SDTV",
  WebDl480p: "WEB-DL 480p",
  BluRay480p: "Blu-ray 480p",
  // Resolution-only rungs: the label names the resolution and is
  // explicit that the source is unknown, never implying a WEB-DL/Blu-ray source.
  UnknownSource720p: "720p (unknown source)",
  WebDl720p: "WEB-DL 720p",
  BluRay720p: "Blu-ray 720p",
  UnknownSource1080p: "1080p (unknown source)",
  WebDl1080p: "WEB-DL 1080p",
  BluRay1080p: "Blu-ray 1080p",
  UnknownSource2160p: "2160p (unknown source)",
  WebDl2160p: "WEB-DL 2160p",
  BluRay2160p: "Blu-ray 2160p",
};

export function qualityTierLabel(tier: string): string {
  return QUALITY_TIER_LABELS[tier] ?? tier;
}

/** The profile language that admits every release. */
export const ANY_LANGUAGE = "any";

// Hand-kept: the list must match `cider_core::Language` (crates/cider-core/src/language.rs), which the write boundary checks.
const RELEASE_LANGUAGE_NAMES: Record<string, string> = {
  en: "English",
  fr: "French",
  de: "German",
  it: "Italian",
  es: "Spanish",
  ru: "Russian",
  ja: "Japanese",
  ko: "Korean",
  zh: "Chinese",
  pt: "Portuguese",
  hi: "Hindi",
  uk: "Ukrainian",
  bg: "Bulgarian",
};

/** Every profile language value, `any` first. */
export const PROFILE_LANGUAGES: readonly string[] = [
  ANY_LANGUAGE,
  ...Object.keys(RELEASE_LANGUAGE_NAMES),
];

/** "Any language", or "<Language> or original" for one admitted language. */
export function profileLanguageLabel(language: string): string {
  if (language === ANY_LANGUAGE) {
    return "Any language";
  }
  return `${RELEASE_LANGUAGE_NAMES[language] ?? language} or original`;
}

/** A release or file tier's label; one wire enum carries both the video and the audio ladder. */
export function releaseTierLabel(tier: string): string {
  return tier in QUALITY_TIER_LABELS ? qualityTierLabel(tier) : audioQualityLabel(tier);
}

/** What a quality profile asks for: "Wants WEB-DL 1080p in English", without "in" for any language. */
export function profileWantsLabel(
  profile: Pick<QualityProfileView, "cutoff" | "language">,
): string {
  const wants = `Wants ${releaseTierLabel(profile.cutoff)}`;
  if (profile.language === ANY_LANGUAGE) {
    return wants;
  }
  return `${wants} in ${RELEASE_LANGUAGE_NAMES[profile.language] ?? profile.language}`;
}

type ReleaseGate = NonNullable<MovieView["release_gate"]>;
type AwaitedRelease = NonNullable<ReleaseGate["release"]>;

/** A release as a row's line: "In cinemas", "Digital release". */
export const RELEASE_LINE = {
  cinema: "In cinemas",
  digital: "Digital release",
  physical: "Physical release",
  digital_and_physical: "Digital and physical release",
} as const satisfies Record<AwaitedRelease, string>;

/** The release a held movie waits for, its first, as a row's line: "In cinemas", "Digital release". */
export function releaseLine(gate: ReleaseGate): string {
  return gate.release === null ? "No release date" : RELEASE_LINE[gate.release];
}

/** The release and its day, as the desktop File column reads it: "In cinemas 3 Dec". */
export function releaseDayLine(gate: ReleaseGate, nowMs: number = Date.now()): string {
  return gate.release === null || gate.opens_at === null
    ? "No release date yet"
    : `${releaseLine(gate)} ${formatDayMonth(gate.opens_at, nowMs)}`;
}

/** When a movie's search starts: "searching now", or "searching from 3 Dec" before its first release. */
export function searchStartPhrase(
  movie: Pick<MovieView, "release_gate">,
  nowMs: number = Date.now(),
): string {
  const gate = movie.release_gate;
  if (gate === null) {
    return "searching now";
  }
  return gate.opens_at === null
    ? "searching once a release date is known"
    : `searching from ${formatDayMonth(gate.opens_at, nowMs)}`;
}

/** The page's sentence for a held movie: "Waiting for the digital release on 3 Dec". */
export function waitingSentence(gate: ReleaseGate, nowMs: number = Date.now()): string {
  if (gate.release === null || gate.opens_at === null) {
    return "Waiting for a release date";
  }
  return `Waiting for the ${AWAITED_RELEASE[gate.release]} on ${formatDayMonth(gate.opens_at, nowMs)}`;
}

/** When a title's last search ended: the newer of its outcome's time and the loop's last search. */
export function outcomeAt(
  outcome: NonNullable<MovieView["last_outcome"]>,
  lastSearchAt: MovieView["last_search_at"],
): string {
  if (!lastSearchAt) {
    return outcome.since;
  }
  return Date.parse(lastSearchAt) > Date.parse(outcome.since) ? lastSearchAt : outcome.since;
}

/**
 * When cider searches next: "next search 14:12", `lead` its words before a time still
 * ahead. A time that has passed is taken up at the loop's next round: "next search soon".
 */
export function nextSearchWords(
  at: string,
  { nowMs = Date.now(), lead = "next search" }: { nowMs?: number; lead?: string } = {},
): string {
  return Date.parse(at) <= nowMs ? "next search soon" : `${lead} ${formatNearTime(at, nowMs)}`;
}

const MINUTES_PER_HOUR = 60;

function cadenceWords(secs: number): string {
  const hours = secs / SECS_PER_HOUR;
  if (Number.isInteger(hours)) {
    return hours === 1 ? "every hour" : `every ${hours} hours`;
  }
  const minutes = Math.round(secs / SECS_PER_MINUTE);
  return `every ${minutes} minutes`;
}

/**
 * When cider starts searching for a movie not out yet: "Searching starts on 3 Dec, then every 4 hours.", or, for an
 * unmonitored movie, its day and that it is not searched.
 */
export function searchStartsNote(
  gate: ReleaseGate,
  { monitored, cadenceSecs }: { monitored: boolean; cadenceSecs: number | undefined },
  nowMs: number = Date.now(),
): string {
  if (!monitored) {
    const out =
      gate.opens_at === null
        ? "No release date yet."
        : `Out on ${formatDayMonth(gate.opens_at, nowMs)}.`;
    return `${out} Cider won't search for it while it is not monitored.`;
  }
  const then = cadenceSecs === undefined ? "" : `, then ${cadenceWords(cadenceSecs)}`;
  return gate.opens_at === null
    ? "Searching starts once its release date is known."
    : `Searching starts on ${formatDayMonth(gate.opens_at, nowMs)}${then}.`;
}

/** A runtime in minutes as "1 h 57 min", or "48 min" under an hour. */
export function runtimeLabel(minutes: number): string {
  const hours = Math.floor(minutes / MINUTES_PER_HOUR);
  const rest = minutes % MINUTES_PER_HOUR;
  if (hours === 0) {
    return `${rest} min`;
  }
  return rest === 0 ? `${hours} h` : `${hours} h ${rest} min`;
}

/** What a quality profile wants, as a value: "WEB-DL 1080p · English". */
export function profileWantsValue(
  profile: Pick<QualityProfileView, "cutoff" | "language">,
): string {
  const tier = releaseTierLabel(profile.cutoff);
  return profile.language === ANY_LANGUAGE
    ? `${tier} · any language`
    : `${tier} · ${RELEASE_LANGUAGE_NAMES[profile.language] ?? profile.language}`;
}
