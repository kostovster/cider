import type {
  AcquisitionGate,
  AcquisitionStatusView,
  MovieView,
  SearchResultView,
} from "@/lib/api";
import { dotJoin, formatDayMonth, formatNearTime, wholePercent } from "@/lib/format";
import { outcomeAt, qualityTierLabel, waitingSentence } from "@/lib/movieMeta";
import { searchResultSentence } from "@/lib/musicMeta";
import { inCinemasSince, stoppedWatchingText } from "@/lib/status";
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

function searchedAt(rfc3339: string, nowMs: number): string {
  return new Date(rfc3339).toDateString() === new Date(nowMs).toDateString()
    ? `today at ${formatNearTime(rfc3339, nowMs)}`
    : `on ${formatDayMonth(rfc3339, nowMs)}`;
}

function searchLine(movie: MovieView, nowMs: number): string | null {
  const searched = movie.last_outcome
    ? outcomeAt(movie.last_outcome, movie.last_search_at)
    : movie.last_search_at;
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

function unmonitoredNote(movie: MovieView, nowMs: number): string {
  return movie.auto_unmonitored_at
    ? stoppedWatchingText(movie.auto_unmonitored_at, nowMs)
    : "Not monitored";
}

/**
 * The movie's sentence from what is served: its state, the release it waits for, how its
 * last search ended and when the next runs, the better copy it is sought for, or what its
 * acquisition read says holds it; `progress` (0–1) is its running download's.
 */
export function movieSentence({
  movie,
  acquisition,
  progress,
  nowMs = Date.now(),
}: {
  movie: MovieView;
  acquisition: AcquisitionStatusView | undefined;
  progress: number | undefined;
  nowMs?: number;
}): MovieSentence {
  const unwatched = movie.monitored ? null : unmonitoredNote(movie, nowMs);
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
      const searched = movie.last_outcome
        ? outcomeSentence(movie.last_outcome.result)
        : "Not searched yet";
      return { sentence: inCinemas ?? searched, detail: searchLine(movie, nowMs) };
    }
    default:
      return unreachable(movie.state, `Unhandled library state: ${String(movie.state)}`);
  }
}
