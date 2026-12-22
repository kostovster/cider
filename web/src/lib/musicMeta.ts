import type { AlbumView, SearchResultView, TrackView } from "@/lib/api";
import { formatCountOf, formatList, formatUtcDay, initialOf } from "@/lib/format";
import { unreachable } from "@/lib/utils";

/**
 * Album release types in cider-core order. Wire values are the `release_type`
 * serde variant names persisted verbatim by storage and the API, so the
 * checkbox / grouping values must match exactly.
 */
export const RELEASE_TYPES = [
  "Album",
  "Ep",
  "Single",
  "Compilation",
  "Live",
  "Soundtrack",
  "Other",
] as const;

const RELEASE_TYPE_LABELS: Record<string, string> = {
  Album: "Albums",
  Ep: "EPs",
  Single: "Singles",
  Compilation: "Compilations",
  Live: "Live",
  Soundtrack: "Soundtrack",
  Other: "Other",
};

/** Plural group heading for a release type (e.g. `Ep` → "EPs"). */
export function releaseTypeLabel(type: string): string {
  return RELEASE_TYPE_LABELS[type] ?? type;
}

const RELEASE_TYPE_SINGULAR_LABELS: Record<string, string> = {
  Album: "Album",
  Ep: "EP",
  Single: "Single",
  Compilation: "Compilation",
  Live: "Live",
  Soundtrack: "Soundtrack",
  Other: "Other",
};

/** Singular badge label for a release type (e.g. `Ep` → "EP"). */
export function releaseTypeSingularLabel(type: string): string {
  return RELEASE_TYPE_SINGULAR_LABELS[type] ?? type;
}

/** What cider does with an artist's new releases, by the release types it monitors of them. */
export function newReleasesLine(types: readonly string[]): string {
  if (types.length === 0) {
    return "cider adds nothing new by them";
  }
  return types.every((type) => type === "Album")
    ? "cider adds their new albums"
    : "cider adds their new releases";
}

/** The uppercased first letter of an artist's name for the placeholder tile, or "?" when empty. */
export function artistInitial(name: string): string {
  return initialOf(name) || "?";
}

/** An album count: `1 album`, `2,539 albums`. */
export function albumCountLabel(count: number): string {
  return formatCountOf(count, { one: "album", many: "albums" });
}

/** A track count: `1 track`, `12 tracks`. */
export function trackCountLabel(count: number): string {
  return formatCountOf(count, { one: "track", many: "tracks" });
}

type TrackSlot = Pick<TrackView, "disc_number" | "number">;

/** Whether an album's tracks carry more than one distinct disc number. */
export function isMultiDisc(tracks: readonly TrackSlot[]): boolean {
  return new Set(tracks.map((track) => track.disc_number)).size > 1;
}

/** A track's number where no disc is named beside it: "2", or "2-1" on a multi-disc album. */
export function trackNumber(track: TrackSlot, multiDisc: boolean): string {
  return multiDisc ? `${track.disc_number}-${track.number}` : `${track.number}`;
}

/** The year of a served release date, or `null` when it has none. */
export function releaseYear(releasedAt: string | null | undefined): number | null {
  if (!releasedAt) {
    return null;
  }
  const ms = Date.parse(releasedAt);
  return Number.isNaN(ms) ? null : new Date(ms).getUTCFullYear();
}

/** What the add of an album says: "Added “4 AM”, searching now", or "…, searching from 1 Jan 2027". */
export function albumAddedNotice(
  album: Pick<AlbumView, "title" | "released_at">,
  nowMs: number = Date.now(),
): string {
  const releasedAt = album.released_at ?? null;
  const start =
    releasedAt !== null && nowMs < Date.parse(releasedAt)
      ? `searching from ${formatUtcDay(releasedAt)}`
      : "searching now";
  return `Added “${album.title}”, ${start}`;
}

/** How a search ended, in a few words: "Nothing found", "Grab failed". */
export function searchResultWord(reason: SearchResultView["reason"]): string {
  switch (reason) {
    case "grabbed":
      return "Grabbed";
    case "no_results":
      return "Nothing found";
    case "all_identity_rejected":
      return "Every release rejected";
    case "unconfirmed":
      return "No release confirmed";
    case "all_refused":
      return "Every release refused";
    case "all_blocklisted":
      return "All releases blocklisted";
    case "all_judged":
      return "Every release tried";
    case "no_capable_client":
      return "No client can take it";
    case "availability_blocked":
      return "Not out yet";
    case "sources_unavailable":
      return "No source available";
    case "search_error":
      return "Search failed";
    case "grab_error":
      return "Grab failed";
    case "unwanted_mid_search":
      return "No longer wanted";
    case "unreached":
      return "Not reached";
    default:
      return unreachable(reason, `Unhandled search result: ${JSON.stringify(reason)}`);
  }
}

/**
 * How a search ended, in `word` (its result's word by default), naming the
 * sources it missed: "Nothing found; The Pirate Bay sat out this search".
 */
export function searchResultSentence(
  result: SearchResultView,
  word: string = searchResultWord(result.reason),
): string {
  const missed = "missed_sources" in result ? (result.missed_sources ?? []) : [];
  return missed.length === 0 ? word : `${word}; ${formatList(missed)} sat out this search`;
}

const REFUSED_SEARCH = {
  all_refused: { one: "not accepted", many: "none accepted" },
  all_identity_rejected: { one: "not this album", many: "none was this album" },
  unconfirmed: { one: "not confirmed", many: "none could be confirmed" },
  all_blocklisted: { one: "blocklisted", many: "all blocklisted" },
  all_judged: { one: "tried", many: "all tried" },
} as const satisfies Partial<
  Record<SearchResultView["reason"], { readonly one: string; readonly many: string }>
>;

type RefusedSearch = Extract<SearchResultView, { reason: keyof typeof REFUSED_SEARCH }>;

function isRefused(result: SearchResultView): result is RefusedSearch {
  return Object.hasOwn(REFUSED_SEARCH, result.reason);
}

/**
 * How an album's search that found releases and took none ended ("429 releases, none
 * accepted"), with the sources it missed; `null` for a search that ended otherwise.
 */
export function refusedSearchSentence(result: SearchResultView): string | null {
  if (!isRefused(result)) {
    return null;
  }
  const words = REFUSED_SEARCH[result.reason];
  const found = formatCountOf(result.candidates, { one: "release", many: "releases" });
  return searchResultSentence(
    result,
    `${found}, ${result.candidates === 1 ? words.one : words.many}`,
  );
}

const AUDIO_QUALITY_LABELS: Record<string, string> = {
  Flac: "FLAC",
  Mp3_320: "MP3-320",
  Mp3_V0: "MP3-V0",
  Vorbis_High: "Vorbis",
  Aac_256: "AAC-256",
  AudioOther: "Other",
};

/**
 * Audio quality tiers in the order a music profile ranks them, worst → best
 * (FLAC on top), with MP3-V0, the last resort, below every other tier. Wire
 * values are the serde variant names.
 */
export const AUDIO_QUALITY_TIERS = [
  "Mp3_V0",
  "AudioOther",
  "Aac_256",
  "Vorbis_High",
  "Mp3_320",
  "Flac",
] as const;

/** The audio tier a music profile grabs only when nothing else it allows was found. */
export const LAST_RESORT_AUDIO_TIER = "Mp3_V0";

/**
 * Display label for an audio quality tier's storage-contract string (the
 * `quality` field on album/file views), falling back to the raw wire value.
 */
export function audioQualityLabel(tier: string): string {
  return AUDIO_QUALITY_LABELS[tier] ?? tier;
}
