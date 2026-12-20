/**
 * Metadata-profile form schema and adapters: the non-UI half of
 * `MetadataProfileDialog`. Which albums cider monitors for an artist comes from
 * the profile's allowed release types; its kind is the template those types
 * start from, and a seeded profile's kind is fixed server-side.
 */
import { z } from "zod";

import type { MetadataProfileRequest, MetadataProfileView } from "@/lib/api";
import { RELEASE_TYPES, releaseTypeLabel } from "@/lib/musicMeta";

export const METADATA_PROFILE_KINDS = ["Standard", "None", "Compilations", "AlbumsOnly"] as const;

type MetadataProfileKind = (typeof METADATA_PROFILE_KINDS)[number];

type ReleaseType = (typeof RELEASE_TYPES)[number];

// The release types each kind starts from, as migrations 0036 and 0125 seed them.
const KIND_RELEASE_TYPES: Record<MetadataProfileKind, readonly ReleaseType[]> = {
  Standard: ["Album", "Ep", "Live", "Soundtrack"],
  None: [],
  Compilations: ["Album", "Ep", "Compilation", "Live", "Soundtrack"],
  AlbumsOnly: ["Album"],
};

export function releaseTypesForKind(kind: MetadataProfileKind): ReleaseType[] {
  return [...KIND_RELEASE_TYPES[kind]];
}

export function parseMetadataProfileKind(value: string): MetadataProfileKind | null {
  return METADATA_PROFILE_KINDS.find((kind) => kind === value) ?? null;
}

/** An empty set is valid: it is what the None kind monitors. */
export const metadataProfileSchema = z.object({
  name: z.string().trim().min(1, "Required"),
  kind: z.enum(METADATA_PROFILE_KINDS),
  allowed_release_types: z.array(z.enum(RELEASE_TYPES)),
});

export type MetadataProfileValues = z.infer<typeof metadataProfileSchema>;

function isReleaseType(value: string): value is ReleaseType {
  return (RELEASE_TYPES as readonly string[]).includes(value);
}

function inReleaseOrder(types: readonly string[]): ReleaseType[] {
  return RELEASE_TYPES.filter((type) => types.includes(type));
}

export function toggleReleaseType(
  allowed: readonly ReleaseType[],
  type: ReleaseType,
): ReleaseType[] {
  return inReleaseOrder(
    allowed.includes(type) ? allowed.filter((entry) => entry !== type) : [...allowed, type],
  );
}

export function newMetadataProfileValues(): MetadataProfileValues {
  return { name: "", kind: "Standard", allowed_release_types: releaseTypesForKind("Standard") };
}

/**
 * Edit-form values for `profile`, or `null` when it holds a kind or release
 * type this client does not know, which the form could not carry back intact.
 */
export function metadataProfileValues(profile: MetadataProfileView): MetadataProfileValues | null {
  const kind = parseMetadataProfileKind(profile.kind);
  if (kind === null || !profile.allowed_release_types.every(isReleaseType)) {
    return null;
  }
  return {
    name: profile.name,
    kind,
    allowed_release_types: inReleaseOrder(profile.allowed_release_types),
  };
}

export function buildMetadataProfileRequest(values: MetadataProfileValues): MetadataProfileRequest {
  return {
    name: values.name,
    kind: values.kind,
    allowed_release_types: inReleaseOrder(values.allowed_release_types),
  };
}

export function releaseTypesSummary(types: readonly ReleaseType[]): string {
  if (types.length === 0) {
    return "Monitors no new releases";
  }
  return types.map((type) => releaseTypeLabel(type)).join(", ");
}
