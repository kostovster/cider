import type { SearchMissingView } from "@/lib/api";
import { unreachable } from "@/lib/utils";

type SearchMissingKind = "movie" | "series" | "artist";

/** Whether the run failed outright rather than finding nothing or running out of time. */
export function searchMissingFailed(
  kind: SearchMissingKind | "album",
  result: SearchMissingView,
): boolean {
  // A movie is one item, so any error is the whole run; a series, an artist or
  // an album that grabbed something, or whose time ran out with searches left for
  // the background search, still reports what it did.
  return kind === "movie"
    ? result.errored > 0
    : result.errored > 0 && result.grabbed === 0 && result.unreached === 0;
}

/** The sentence that confirms a finished Search missing run, as its toast. */
export function searchMissingMessage(kind: SearchMissingKind, result: SearchMissingView): string {
  switch (kind) {
    case "movie":
      return movieMessage(result);
    case "series":
      return seriesMessage(result);
    case "artist":
      return artistMessage(result);
    default:
      return unreachable(kind, `Unknown search-missing kind: ${String(kind)}`);
  }
}

const RAN_OUT_OF_TIME = "The search ran out of time";

// A search the run's time limit cut short counts as errored, and the wanted ones
// after it as unreached.
function ranOutOfTime(result: SearchMissingView): boolean {
  return result.errored > 0 && result.unreached > 0;
}

function movieMessage(result: SearchMissingView): string {
  if (result.grabbed > 0) {
    return "Grabbed a release";
  }
  if (result.unreached > 0) {
    return "Left for the background search";
  }
  if (result.considered === 0) {
    return "Nothing to grab: already have it, or not monitored";
  }
  return "Searched and found no release";
}

function seriesMessage(result: SearchMissingView): string {
  // `unreached` counts searches, not episodes: a season pack and each episode it
  // covers are searched separately.
  const searches = `search${result.unreached === 1 ? "" : "es"} left for the background search`;
  const leftover = result.unreached > 0 ? `, ${result.unreached} more ${searches}` : "";
  if (result.grabbed > 0) {
    return `Grabbed ${result.grabbed} missing episode${result.grabbed === 1 ? "" : "s"}${leftover}`;
  }
  if (result.considered === 0) {
    if (result.unreached === 0) {
      return "Nothing missing to grab";
    }
    return `${result.unreached} ${searches}`;
  }
  if (ranOutOfTime(result)) {
    return `${RAN_OUT_OF_TIME}${leftover}`;
  }
  return `Searched ${result.considered} missing episode${
    result.considered === 1 ? "" : "s"
  } and found no release${leftover}`;
}

function artistMessage(result: SearchMissingView): string {
  const leftover =
    result.unreached > 0 ? `, ${result.unreached} left for the background search` : "";
  if (result.grabbed > 0) {
    return `Grabbed ${result.grabbed} missing album${result.grabbed === 1 ? "" : "s"}${leftover}`;
  }
  if (result.considered === 0) {
    if (result.unreached === 0) {
      return "Nothing missing to grab";
    }
    return `${result.unreached} missing album${
      result.unreached === 1 ? "" : "s"
    } left for the background search`;
  }
  if (ranOutOfTime(result)) {
    return `${RAN_OUT_OF_TIME}${leftover}`;
  }
  return `Searched ${result.considered} missing album${
    result.considered === 1 ? "" : "s"
  } and found no release${leftover}`;
}

/** The sentence that confirms one album's finished Search missing run, naming it. */
export function albumSearchMissingMessage(title: string, result: SearchMissingView): string {
  if (result.grabbed > 0) {
    return `Grabbed ${title}`;
  }
  if (result.unreached > 0) {
    return `${title} is left for the background search`;
  }
  if (result.considered === 0) {
    return `Nothing missing to grab for ${title}`;
  }
  return `No release found for ${title}`;
}
