/**
 * The scan review screen's route and the facts its copy is written from: what a
 * row's folder is called, why a candidate matched, the tags a file carries and
 * what a kept refusal left out.
 */

import type { LucideIcon } from "lucide-react";
import { z } from "zod";

import type { FileTagsView, MatchWhy, ReviewItemView, ReviewRefusalView } from "@/lib/api";
import { formatCountOf, formatDuration, formatList, upperFirst, wholePercent } from "@/lib/format";
import { MEDIA, TITLE_LIBRARY } from "@/lib/libraryMedia";

/** The review screen's route, reachable from the wizard and the Settings card. */
export const SCAN_REVIEW_PATH = "/admin/library/review";

/** The search that selects one review row, kept in the URL so a reload reopens it. */
export function itemSearch(id: number): string {
  return `?item=${id}`;
}

/** The icon of a review row's library: a disc for music, film or TV otherwise. */
export function mediaIcon(item: ReviewItemView): LucideIcon {
  return MEDIA[TITLE_LIBRARY[item.media_type]].icon;
}

const CANDIDATE_KIND: Readonly<Record<ReviewItemView["media_type"], "movie" | "series" | "album">> =
  {
    movie: "movie",
    series: "series",
    music: "album",
  };

/** What a review row's candidates are: movies, series, or albums for a music row. */
export function candidateKind(item: ReviewItemView): "movie" | "series" | "album" {
  return CANDIDATE_KIND[item.media_type];
}

/** One ranked candidate of a review row, as the scan or a search scored it. */
export type ReviewCandidate = ReviewItemView["candidates"][number];

/** Why a refused album Adopt left a file of the folder unrecorded. */
export type UnrecordedCause = ReviewRefusalView["files"][number]["cause"];

const parsedGuessSchema = z.object({
  title: z.string().nullish(),
  series_title: z.string().nullish(),
  artist: z.string().nullish(),
  album: z.string().nullish(),
  album_year: z.number().nullish(),
  year: z.number().nullish(),
});

type ParsedGuess = z.infer<typeof parsedGuessSchema>;

function parsedGuessOf(item: ReviewItemView): ParsedGuess | null {
  const parsed = parsedGuessSchema.safeParse(item.parsed_guess);
  return parsed.success ? parsed.data : null;
}

/** The last part of a row's path: the folder, or a movie's file. */
export function folderName(item: ReviewItemView): string {
  const parts = item.path.split("/").filter((part) => part !== "");
  return parts.at(-1) ?? item.path;
}

/** The artist the scan parsed from a music row's folder; `null` for a movie or a series. */
export function folderArtist(item: ReviewItemView): string | null {
  return parsedGuessOf(item)?.artist ?? null;
}

/** The title a search starts from: the parsed album or title, else the folder's name. */
export function searchSeed(item: ReviewItemView): string {
  const guess = parsedGuessOf(item);
  return guess?.album ?? guess?.series_title ?? guess?.title ?? folderName(item);
}

/** A match score as a whole percent: `92%`. */
export function matchPercent(score: number): string {
  return `${wholePercent(score)}%`;
}

const WHY_PARTS = ["artist", "title", "year"] as const;

/**
 * What a candidate's score rests on, as one line: "Artist, title and year match
 * the folder", "Artist matches, title differs". `null` when nothing is known.
 */
export function whyLine(why: MatchWhy | null): string | null {
  if (why === null) return null;
  const matches = WHY_PARTS.filter((part) => why[part] === "matches");
  const differs = WHY_PARTS.filter((part) => why[part] === "differs");
  const matched =
    matches.length > 0
      ? `${formatList(matches)} ${matches.length === 1 ? "matches" : "match"}`
      : null;
  const differed =
    differs.length > 0
      ? `${formatList(differs)} ${differs.length === 1 ? "differs" : "differ"}`
      : null;
  if (matched !== null && differed !== null) return upperFirst(`${matched}, ${differed}`);
  if (matched !== null) return upperFirst(`${matched} the folder`);
  if (differed !== null) return upperFirst(`${differed} from the folder`);
  return null;
}

function discAndTrack(tags: FileTagsView): string | null {
  const disc = tags.disc === null ? null : `disc ${tags.disc}`;
  const track = tags.track === null ? null : `track ${tags.track}`;
  const both = [disc, track].filter((part) => part !== null);
  return both.length > 0 ? both.join(", ") : null;
}

/**
 * The tags read from a file, as one line: "Tags: Home · 20syl · disc 2, track 2".
 * The artist tag shows only where it differs from the folder's artist; `null`
 * when the file carries none of the tags.
 */
export function tagsLine(tags: FileTagsView | null, artist: string | null): string | null {
  if (tags === null) return null;
  const otherArtist =
    tags.artist !== null && tags.artist.trim().toLowerCase() !== artist?.trim().toLowerCase()
      ? tags.artist
      : null;
  const parts = [
    tags.album,
    otherArtist,
    discAndTrack(tags),
    tags.length_ms === null ? null : formatDuration(tags.length_ms),
  ].filter((part) => part !== null && part !== "");
  return parts.length > 0 ? `Tags: ${parts.join(" · ")}` : null;
}

interface CauseGroup<T, C extends string> {
  readonly cause: C;
  readonly items: readonly T[];
}

/** `items` grouped by their cause in first-seen order; an item with no cause is left out. */
export function causeGroups<T, C extends string>(
  items: readonly T[],
  causeOf: (item: T) => C | null,
): CauseGroup<T, C>[] {
  const groups = new Map<C, T[]>();
  for (const item of items) {
    const cause = causeOf(item);
    if (cause === null) continue;
    const group = groups.get(cause);
    if (group === undefined) groups.set(cause, [item]);
    else group.push(item);
  }
  return [...groups].map(([cause, grouped]) => ({ cause, items: grouped }));
}

interface CauseWording {
  readonly line: string;
  // The phrase the refusal's sentence counts the files by; a bare phrase counts none.
  readonly files: { readonly one: string; readonly many: string } | string;
}

const CAUSE_WORDING: Readonly<Record<UnrecordedCause, CauseWording>> = {
  no_album: {
    line: "The album is no longer in the library",
    files: "the album is no longer in the library",
  },
  no_track_number: {
    line: "No track number in its tags or name",
    files: { one: "file has no track number", many: "files have no track number" },
  },
  no_slot: {
    line: "The album has no track at this disc and number",
    files: { one: "file has no track at its number", many: "files have no track at their number" },
  },
  title_disagrees: {
    line: "The title disagrees with the track at this disc and number",
    files: { one: "title disagrees with its track", many: "titles disagree with their track" },
  },
  untitled: {
    line: "The file has no title tag to compare with the track",
    files: { one: "file has no title tag", many: "files have no title tag" },
  },
  no_track: {
    line: "It matches no track of the album",
    files: { one: "file matches no track", many: "files match no track" },
  },
  held_track: {
    line: "Its track already holds a file",
    files: {
      one: "file duplicates a track already held",
      many: "files duplicate tracks already held",
    },
  },
  competing_claim: {
    line: "Another file of the folder claims its track",
    files: {
      one: "file claims a track another file claims",
      many: "files claim tracks other files claim",
    },
  },
  conflict: {
    line: "Another file holds its destination",
    files: { one: "file's place is taken", many: "files' places are taken" },
  },
  on_another_album: {
    line: "Another album records it",
    files: { one: "file is on another album", many: "files are on another album" },
  },
  tagged_for_another_album: {
    line: "Its tags name another album",
    files: { one: "file is tagged for another album", many: "files are tagged for another album" },
  },
  non_utf8_path: {
    line: "Its path is not UTF-8",
    files: {
      one: "file has a path that is not UTF-8",
      many: "files have paths that are not UTF-8",
    },
  },
};

/** A refused file's cause, as its line: "The album has no track at this disc and number". */
export function causeLine(cause: UnrecordedCause): string {
  return CAUSE_WORDING[cause].line;
}

function causeFiles(cause: UnrecordedCause, count: number): string {
  const { files } = CAUSE_WORDING[cause];
  return typeof files === "string" ? files : formatCountOf(count, files);
}

/** The candidate a row's kept refusal refuses; none when a retry can clear the refusal. */
export function refusedCandidateId(item: ReviewItemView): string | null {
  const refusal = item.last_refusal;
  return refusal && !refusal.retryable ? refusal.candidate_id : null;
}

/**
 * A kept refusal in one sentence: the album no file fits, then each cause with
 * how many files it left out; a refusal naming no file reads as answered.
 */
export function refusalSummary(
  refusal: ReviewRefusalView,
  candidates: readonly ReviewCandidate[],
): string {
  const groups = causeGroups(refusal.files, (file) => file.cause);
  if (groups.length === 0) return upperFirst(refusal.message);
  const title =
    candidates.find((candidate) => candidate.id === refusal.candidate_id)?.title ??
    "the chosen album";
  const causes = groups.map(({ cause, items }) => causeFiles(cause, items.length)).join(", ");
  return `No file fits ${title}: ${causes}.`;
}
