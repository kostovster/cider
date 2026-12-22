/**
 * Quality-profile form schema + adapters. The non-UI half of
 * `QualityProfileDialog`: the rhf+zod form schema, the media-type ladder
 * selector, and the wire-payload adapter (form values → POST/PUT body). Kept
 * apart from the dialog JSX so the form logic is unit-readable and uniform
 * across movies / tv / music — the only per-profile difference is which ladder
 * renders.
 */
import { z } from "zod";

import type { LibraryMediaView, QualityProfileRequest, QualityProfileView } from "@/lib/api";
import { LIBRARY_MEDIA } from "@/lib/libraryMedia";
import { ANY_LANGUAGE, QUALITY_TIERS, qualityTierLabel } from "@/lib/movieMeta";
import { AUDIO_QUALITY_TIERS, audioQualityLabel } from "@/lib/musicMeta";

export interface TierLadder {
  /** Tiers worst → best (video) / worst → best by preference (audio). */
  tiers: readonly string[];
  label: (tier: string) => string;
}

const VIDEO_LADDER: TierLadder = { tiers: QUALITY_TIERS, label: qualityTierLabel };

export const MEDIA_LADDERS: Record<LibraryMediaView, TierLadder> = {
  movies: VIDEO_LADDER,
  tv: VIDEO_LADDER,
  music: { tiers: AUDIO_QUALITY_TIERS, label: audioQualityLabel },
};

// The profile's ladder, or `null` when the profile cannot be edited coherently: its cutoff or allowed tiers fall outside it.
function ladderForProfile(
  profile: Pick<QualityProfileView, "media_type" | "allowed" | "cutoff">,
): TierLadder | null {
  const ladder = MEDIA_LADDERS[profile.media_type];
  if (
    !ladder.tiers.includes(profile.cutoff) ||
    !profile.allowed.every((tier) => ladder.tiers.includes(tier))
  ) {
    return null;
  }
  return ladder;
}

/**
 * One schema for create and edit. The name is editable on both (a rename is a
 * PUT of the full request); the media type is chosen at create and the edit
 * form only carries the profile's own through. `language` has no default: the
 * edit form always carries the profile's own, so a save never blanks it.
 */
export const qualityProfileSchema = z
  .object({
    name: z.string().trim().min(1, "Required"),
    media_type: z.enum(LIBRARY_MEDIA),
    allowed: z.array(z.string()).min(1, "Select at least one tier"),
    cutoff: z.string().min(1, "Required"),
    upgrade_allowed: z.boolean(),
    language: z.string().min(1, "Required"),
  })
  .refine((values) => values.allowed.includes(values.cutoff), {
    message: "“Upgrade until” must be a ticked quality",
    path: ["cutoff"],
  });

export type QualityProfileValues = z.infer<typeof qualityProfileSchema>;

/**
 * Toggle `tier` in/out of `allowed`, keeping the result in ladder order. When
 * toggling off the current cutoff, move the cutoff to the best remaining tier
 * so it never leaves the selection (a 400 at the write boundary).
 */
export function toggleTierInPolicy(
  ladder: TierLadder,
  allowed: readonly string[],
  cutoff: string,
  tier: string,
): { allowed: string[]; cutoff: string } {
  const selected = new Set(allowed);
  if (selected.has(tier)) {
    selected.delete(tier);
  } else {
    selected.add(tier);
  }
  const nextAllowed = ladder.tiers.filter((entry) => selected.has(entry));
  const nextCutoff = selected.has(cutoff) ? cutoff : ([...nextAllowed].reverse()[0] ?? "");
  return { allowed: nextAllowed, cutoff: nextCutoff };
}

/** The cutoff-eligible tiers (the currently-selected ones), best → worst. */
export function cutoffOptionsFor(ladder: TierLadder, allowed: readonly string[]): string[] {
  return [...ladder.tiers].reverse().filter((tier) => allowed.includes(tier));
}

/**
 * Sensible create defaults for a media type: prefill from that media type's
 * seeded (else first) profile's policy when it is representable on the ladder,
 * otherwise the whole ladder allowed with the best tier as cutoff. The language
 * is that profile's (any when there is none); music always admits any.
 */
export function policyDefaultsForMediaType(
  mediaType: LibraryMediaView,
  profiles: readonly QualityProfileView[],
): { allowed: string[]; cutoff: string; upgrade_allowed: boolean; language: string } {
  const ladder = MEDIA_LADDERS[mediaType];
  const seed =
    profiles.find((p) => p.media_type === mediaType && p.seeded) ??
    profiles.find((p) => p.media_type === mediaType);
  const language = mediaType === "music" || seed === undefined ? ANY_LANGUAGE : seed.language;
  if (seed !== undefined && ladderForProfile(seed) !== null) {
    return {
      allowed: ladder.tiers.filter((tier) => seed.allowed.includes(tier)),
      cutoff: seed.cutoff,
      upgrade_allowed: seed.upgrade_allowed,
      language,
    };
  }
  return {
    allowed: [...ladder.tiers],
    cutoff: [...ladder.tiers].reverse()[0] ?? "",
    upgrade_allowed: true,
    language,
  };
}

/** Edit-form values for `profile`, or `null` when it cannot be edited coherently. */
export function qualityProfileValues(profile: QualityProfileView): QualityProfileValues | null {
  if (ladderForProfile(profile) === null) {
    return null;
  }
  return {
    name: profile.name,
    media_type: profile.media_type,
    allowed: [...profile.allowed],
    cutoff: profile.cutoff,
    upgrade_allowed: profile.upgrade_allowed,
    language: profile.language,
  };
}

/**
 * Build the POST/PUT body from form values. `preferred_order` is derived best →
 * worst among the selected tiers: the FE ladder arrays run worst → best in
 * preference for both video and audio, so reversing then filtering to the
 * selection yields the scorer's best-first preference order. A music profile
 * always sends `any` and no upgrades, the only values the write boundary
 * accepts for it.
 */
export function buildQualityProfileRequest(values: QualityProfileValues): QualityProfileRequest {
  const ladder = MEDIA_LADDERS[values.media_type];
  const selected = new Set(values.allowed);
  const preferred_order = [...ladder.tiers].reverse().filter((tier) => selected.has(tier));
  const allowed = ladder.tiers.filter((tier) => selected.has(tier));
  return {
    name: values.name,
    media_type: values.media_type,
    allowed,
    preferred_order,
    upgrade_allowed: values.media_type === "music" ? false : values.upgrade_allowed,
    cutoff: values.cutoff,
    language: values.media_type === "music" ? ANY_LANGUAGE : values.language,
  };
}
