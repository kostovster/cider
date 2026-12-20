import type { AcquisitionStatusView, HistoryLineView } from "@/lib/api";
import { lowerFirst } from "@/lib/format";
import { searchResultSentence } from "@/lib/musicMeta";
import { lineEntry, type HistoryEntry } from "@/routes/admin/music/history";
import { HistoryLines } from "@/routes/admin/music/history-lines";

function lastSearch(acquisition: AcquisitionStatusView | undefined): HistoryEntry | null {
  if (acquisition?.last_search_at == null || acquisition.last_outcome === null) {
    return null;
  }
  const word = searchResultSentence(acquisition.last_outcome.result);
  return {
    key: "searched",
    album: null,
    text: `Searched · ${lowerFirst(word)}`,
    release: null,
    at: acquisition.last_search_at,
  };
}

/**
 * The album's history, newest first: its last search, when one ran, then each
 * release's grabs, imports and failures, a line per kind and day.
 */
export function AlbumHistory({
  lines,
  acquisition,
}: {
  lines: readonly HistoryLineView[];
  acquisition: AcquisitionStatusView | undefined;
}) {
  const search = lastSearch(acquisition);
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
