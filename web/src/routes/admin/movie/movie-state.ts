import type {
  AcquisitionGate,
  AcquisitionStatusView,
  MovieView,
  SearchResultView,
} from "@/lib/api";
import { dotJoin, formatDayMonth, formatNearTime, wholePercent } from "@/lib/format";
import { outcomeAt, qualityTierLabel, waitingSentence } from "@/lib/movieMeta";
import { searchResultSentence } from "@/lib/musicMeta";
import { BEST_QUALITY, inCinemasSince, notMonitored } from "@/lib/status";
import { unreachable } from "@/lib/utils";

interface MovieSentence {
  readonly sentence: string;
  readonly detail: string | null;
}

function timesWord(count: number): string {
  return count === 2 ? "twice" : `${count} times`;
}

function blocklistedSentence(candidates: number): string {
  if (candidates === 1) {
    return "The one release found is blocklisted";
  }
  return candidates === 2
    ? "Both releases found are blocklisted"
    : `All ${candidates} releases found are blocklisted`;
}

function outcomeSentence(result: SearchResultView): string {
  return result.reason === "all_blocklisted"
    ? searchResultSentence(result, blocklistedSentence(result.candidates))
    : searchResultSentence(result);
}

function lastSearched(movie: MovieView): string | null {
  return movie.last_outcome
    ? outcomeAt(movie.last_outcome, movie.last_search_at)
    : (movie.last_search_at ?? null);
}

// A search that ended in a grab, or that ran while the movie still held its file, says
// nothing of the search for the copy it lacks now.
function missingSentence(movie: MovieView, fileWentAt: string | null): string {
  const searched = lastSearched(movie);
  const heldThen =
    fileWentAt !== null && (searched === null || Date.parse(searched) < Date.parse(fileWentAt));
  if (heldThen || movie.last_outcome?.result.reason === "grabbed") {
    return "Looking for another copy";
  }
  return movie.last_outcome ? outcomeSentence(movie.last_outcome.result) : "Not searched yet";
}

function searchedAt(rfc3339: string, nowMs: number): string {
  return new Date(rfc3339).toDateString() === new Date(nowMs).toDateString()
    ? `today at ${formatNearTime(rfc3339, nowMs)}`
    : `on ${formatDayMonth(rfc3339, nowMs)}`;
}

function searchLine(movie: MovieView, nowMs: number): string | null {
  const searched = lastSearched(movie);
  const line = dotJoin([
    searched ? `Searched ${searchedAt(searched, nowMs)}` : null,
    movie.next_search_at
      ? `${searched ? "next" : "Next"} search ${formatNearTime(movie.next_search_at, nowMs)}`
      : null,
  ]);
  return line || null;
}

function heldBy(gates: readonly AcquisitionGate[], nowMs: number): MovieSentence | null {
  for (const gate of gates) {
    if (gate.kind === "failure_backoff") {
      return {
        sentence: `Its grab failed ${timesWord(gate.consecutive_failures)} in a row`,
        detail: `Next try ${formatNearTime(gate.until, nowMs)}`,
      };
    }
    if (gate.kind === "open_grab") {
      return { sentence: "A grab is waiting to be imported", detail: null };
    }
  }
  return null;
}

function betterCopyLine(movie: MovieView, progress: number | undefined, nowMs: number): string {
  if (progress !== undefined) {
    return `Downloading a better copy ${wholePercent(progress)}%`;
  }
  return dotJoin([
    "Looking for a better copy",
    movie.next_search_at ? `next search ${formatNearTime(movie.next_search_at, nowMs)}` : null,
  ]);
}

/**
 * The movie's sentence from what is served: its state, the release it waits for, how its
 * last search ended and when the next runs, the better copy it is sought for, or what its
 * acquisition read says holds it; `progress` (0–1) is its running download's, `fileWentAt`
 * when its last file was deleted.
 */
export function movieSentence({
  movie,
  acquisition,
  progress,
  fileWentAt = null,
  nowMs = Date.now(),
}: {
  movie: MovieView;
  acquisition: AcquisitionStatusView | undefined;
  progress: number | undefined;
  fileWentAt?: string | null;
  nowMs?: number;
}): MovieSentence {
  const unwatched = movie.best_quality_reached ? BEST_QUALITY : notMonitored(movie);
  switch (movie.state) {
    case "available":
      return {
        sentence:
          movie.quality && movie.quality !== "Unknown"
            ? `Available in ${qualityTierLabel(movie.quality)}`
            : "Available",
        detail: movie.seeks_better_copy ? betterCopyLine(movie, progress, nowMs) : unwatched,
      };
    case "downloading":
      return {
        sentence: progress === undefined ? "Downloading" : `Downloading ${wholePercent(progress)}%`,
        detail: unwatched,
      };
    case "upcoming":
      return {
        sentence: movie.release_gate ? waitingSentence(movie.release_gate, nowMs) : "Not out yet",
        detail: unwatched,
      };
    case "missing": {
      const inCinemas =
        movie.only_in_cinemas_since === null
          ? null
          : inCinemasSince(movie.only_in_cinemas_since, nowMs);
      if (unwatched !== null) {
        return { sentence: inCinemas ?? "No file", detail: unwatched };
      }
      const held = heldBy(acquisition?.gates ?? [], nowMs);
      if (held !== null) {
        return held;
      }
      return {
        sentence: inCinemas ?? missingSentence(movie, fileWentAt),
        detail: searchLine(movie, nowMs),
      };
    }
    default:
      return unreachable(movie.state, `Unhandled library state: ${String(movie.state)}`);
  }
}
