import type { SearchMissingView } from "@/lib/api";
import { formatCountOf } from "@/lib/format";
import { albumCountLabel } from "@/lib/musicMeta";
import { unreachable } from "@/lib/utils";

/**
 * What a Search missing runs over: a movie, for a file or for a better copy than the one it
 * holds, a series' missing episodes, an artist's monitored albums, or one album. The title
 * is what its notice names.
 */
export type SearchMissingTarget =
  | {
      readonly kind: "movie";
      readonly id: number;
      readonly title: string;
      readonly seeks: "file" | "better_copy";
    }
  | {
      readonly kind: "series" | "artist" | "album";
      readonly id: number;
      readonly title: string;
    };

/** Whether the run failed outright rather than finding nothing or running out of time. */
export function searchMissingFailed(
  kind: SearchMissingTarget["kind"],
  result: SearchMissingView,
): boolean {
  // A movie is one item, so any error is the whole run; a series, an artist or
  // an album that grabbed something, or whose time ran out with searches left for
  // the background search, still reports what it did.
  return kind === "movie"
    ? result.errored > 0
    : result.errored > 0 && result.grabbed === 0 && result.unreached === 0;
}

/** What a finished Search missing run says, and whether it found something to download. */
export interface SearchNotice {
  readonly found: boolean;
  readonly text: string;
}

/** The notice of a finished Search missing run, naming its title. */
export function searchNotice(target: SearchMissingTarget, result: SearchMissingView): SearchNotice {
  const { considered, grabbed, unreached } = result;
  const title = `“${target.title}”`;
  if (grabbed > 0) {
    return { found: true, text: `${foundWords(target, grabbed)}${theOthers(target, unreached)}` };
  }
  if (considered === 0) {
    return {
      found: false,
      text:
        unreached > 0
          ? `${title} is searched in the background`
          : `Nothing left to search for ${title}`,
    };
  }
  if (target.kind === "movie" && target.seeks === "better_copy") {
    return { found: false, text: `No better copy of ${title} found` };
  }
  const yet = unreached > 0 ? " yet" : "";
  return {
    found: false,
    text: `Nothing found for ${title}${yet}${theOthers(target, unreached)}`,
  };
}

function foundWords(target: SearchMissingTarget, grabbed: number): string {
  const title = `“${target.title}”`;
  switch (target.kind) {
    case "movie":
      return target.seeks === "better_copy"
        ? `Downloading a better copy of ${title}`
        : `Downloading ${title}`;
    case "series":
      return `Downloading ${formatCountOf(grabbed, { one: "release", many: "releases" })} for ${title}`;
    case "artist":
      return `Downloading ${albumCountLabel(grabbed)} by ${target.title}`;
    case "album":
      return `Downloading ${title}`;
    default:
      return unreachable(target, `Unknown search target: ${String(target)}`);
  }
}

// `unreached` counts searches, not episodes: a season pack and each episode it covers are
// searched separately. An artist has one search per album.
function theOthers(target: SearchMissingTarget, unreached: number): string {
  if (unreached === 0) {
    return "";
  }
  if (target.kind === "artist") {
    return unreached === 1
      ? ". The other album is searched in the background."
      : `. The other ${albumCountLabel(unreached)} are searched in the background.`;
  }
  return unreached === 1
    ? ". The other search runs in the background."
    : `. The other ${formatCountOf(unreached, { one: "search", many: "searches" })} run in the background.`;
}
