import type { FileNote, HistoryLineView } from "@/lib/api";
import { IMPORT_CONFLICT_LABEL } from "@/lib/failure-reasons";
import { lowerFirst } from "@/lib/format";
import { trackCountLabel } from "@/lib/musicMeta";

const EVENT_WORDS: Readonly<Record<string, string>> = {
  grabbed: "Grabbed",
  imported: "Imported",
  upgraded: "Upgraded",
  failed: "Failed",
  deleted: "Deleted",
};

const NOTE_WORDS: Readonly<Record<FileNote, string>> = {
  import_conflict: lowerFirst(IMPORT_CONFLICT_LABEL),
  file_vanished: "disappeared outside cider",
};

interface AlbumRef {
  readonly id: number;
  readonly title: string;
}

export interface HistoryEntry {
  readonly key: string;
  readonly album: AlbumRef | null;
  readonly text: string;
  readonly release: string | null;
  readonly at: string;
  /** Makes the line a button. */
  readonly onOpen?: () => void;
}

/** A served History line as an entry, led by `album` when it names one. */
export function lineEntry(line: HistoryLineView, album: AlbumRef | null): HistoryEntry {
  const event = `${EVENT_WORDS[line.event] ?? line.event} ${trackCountLabel(line.track_count)}`;
  return {
    key: `${line.album_id}|${line.event}|${line.release_title ?? ""}|${line.note ?? ""}|${line.at}`,
    album,
    text: line.note === null ? event : `${event} · ${NOTE_WORDS[line.note]}`,
    release: line.release_title,
    at: line.at,
  };
}
