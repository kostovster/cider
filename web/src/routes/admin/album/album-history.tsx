import type { AcquisitionStatusView, HistoryLineView } from "@/lib/api";
import { lowerFirst } from "@/lib/format";
import { outcomeAt } from "@/lib/movieMeta";
import { refusedSearchSentence, searchResultSentence } from "@/lib/musicMeta";
import { lineEntry, type HistoryEntry } from "@/routes/admin/music/history";
import { HistoryLines } from "@/routes/admin/music/history-lines";

function lastSearch(
  acquisition: AcquisitionStatusView | undefined,
  onFindReleases: () => void,
): HistoryEntry | null {
  if (!acquisition?.last_outcome) {
    return null;
  }
  const { result } = acquisition.last_outcome;
  const refused = refusedSearchSentence(result);
  return {
    key: "searched",
    album: null,
    text: `Searched · ${refused ?? lowerFirst(searchResultSentence(result))}`,
    release: null,
    at: outcomeAt(acquisition.last_outcome, acquisition.last_search_at),
    ...(refused === null ? {} : { onOpen: onFindReleases }),
  };
}

/**
 * The album's history, newest first: its last search, when one ran, then each
 * release's grabs, imports and failures, a line per kind and day. A search that
 * found releases and took none opens them through `onFindReleases`.
 */
export function AlbumHistory({
  lines,
  acquisition,
  onFindReleases,
}: {
  lines: readonly HistoryLineView[];
  acquisition: AcquisitionStatusView | undefined;
  onFindReleases: () => void;
}) {
  const search = lastSearch(acquisition, onFindReleases);
  const entries = [
    ...(search === null ? [] : [search]),
    ...lines.map((line) => lineEntry(line, null)),
  ].sort((a, b) => Date.parse(b.at) - Date.parse(a.at));
  return (
    <HistoryLines
      entries={entries}
      empty="Nothing has been searched, grabbed or imported for this album yet."
    />
  );
}
