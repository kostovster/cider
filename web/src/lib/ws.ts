import { useEffect, useState } from "react";

import { useQueryClient, type QueryClient, type QueryKey } from "@tanstack/react-query";
import { z } from "zod";

import type {
  LibraryMediaView,
  MissingSearchProgress,
  QueueItemView,
  ScanStatusView,
  SubtitlesView,
} from "@/lib/api";
import { LIBRARY_MEDIA, libraryMediaOf } from "@/lib/libraryMedia";
import { forgetInLookups, REMOVED_KIND } from "@/lib/lookups";
import { queryKeys } from "@/lib/queryKeys";

const WS_MARKER = "cider.v1";
const EVENT_QUEUE_UPDATE = "queue.update";
const EVENT_LIBRARY_UPDATE = "library.update";
const ACTION_REMOVED = "removed";
const EVENT_SCAN_PROGRESS = "scan.progress";
const EVENT_SUBTITLES_PROGRESS = "subtitles.progress";
const EVENT_MISSING_SEARCH_PROGRESS = "missing_search.progress";
const RECONNECT_BASE_MS = 1000;
const RECONNECT_MAX_MS = 30000;

interface LibraryChange {
  media_type: string;
  action: string;
  id: number;
}

// The `scan.progress` payload: `ScanStatusView`'s counters and root folders
// plus two display hints, so a frame can accelerate the polled scan-status
// cache between `refetchInterval` ticks.
type ScanProgress = Pick<
  ScanStatusView,
  | "state"
  | "total_seen"
  | "confident"
  | "needs_review"
  | "no_match"
  | "tidied_albums"
  | "named_songs"
  | "naming"
  | "deferred"
  | "roots"
> & {
  waiting_on: string | null;
  current_root: string | null;
  current_unit: string | null;
};

type ServerEvent =
  | { kind: "queue"; items: QueueItemView[] }
  | { kind: "library"; change: LibraryChange }
  | { kind: "scan"; progress: ScanProgress }
  | { kind: "subtitles"; view: SubtitlesView }
  | { kind: "missingSearch"; progress: MissingSearchProgress };

const COUNT = z.number().int().nonnegative();

const MISSING_SEARCH_PROGRESS: z.ZodType<MissingSearchProgress> = z.object({
  artists_total: COUNT,
  artists_done: COUNT,
  tally: z.object({
    considered: COUNT,
    grabbed: COUNT,
    rejected: COUNT,
    unmatched: COUNT,
    unreached: COUNT,
    errored: COUNT,
  }),
});

function wsUrl(): string {
  const scheme = window.location.protocol === "https:" ? "wss:" : "ws:";
  return `${scheme}//${window.location.host}/ws`;
}

function parseServerEvent(raw: unknown): ServerEvent | null {
  if (typeof raw !== "string") {
    return null;
  }
  let message: unknown;
  try {
    message = JSON.parse(raw);
  } catch {
    return null;
  }
  if (typeof message !== "object" || message === null) {
    return null;
  }
  const event: { type?: unknown; payload?: unknown } = message;
  /* eslint-disable @typescript-eslint/consistent-type-assertions -- these payloads' types are the server's own, and the browser holds nothing to check them with */
  if (event.type === EVENT_QUEUE_UPDATE && Array.isArray(event.payload)) {
    return { kind: "queue", items: event.payload as QueueItemView[] };
  }
  if (
    event.type === EVENT_LIBRARY_UPDATE &&
    typeof event.payload === "object" &&
    event.payload !== null
  ) {
    return { kind: "library", change: event.payload as LibraryChange };
  }
  if (
    event.type === EVENT_SCAN_PROGRESS &&
    typeof event.payload === "object" &&
    event.payload !== null
  ) {
    return { kind: "scan", progress: event.payload as ScanProgress };
  }
  if (
    event.type === EVENT_SUBTITLES_PROGRESS &&
    typeof event.payload === "object" &&
    event.payload !== null
  ) {
    return { kind: "subtitles", view: event.payload as SubtitlesView };
  }
  /* eslint-enable @typescript-eslint/consistent-type-assertions */
  if (event.type === EVENT_MISSING_SEARCH_PROGRESS) {
    const progress = MISSING_SEARCH_PROGRESS.safeParse(event.payload);
    return progress.success ? { kind: "missingSearch", progress: progress.data } : null;
  }
  return null;
}

const LIBRARY_KEYS: Readonly<Record<LibraryMediaView, readonly QueryKey[]>> = {
  movies: [queryKeys.moviesAll()],
  tv: [queryKeys.seriesAll()],
  music: [queryKeys.artistsAll(), queryKeys.albumsAll()],
};

/**
 * Re-reads what a change to a title of `libraries` can move: their lists and pages,
 * the search over the library, the calendar, Home, Downloads, the blocklist, the root
 * folders' free space and the settings that count titles. Never rejects: a failed
 * re-read lands in that query's error state.
 */
export async function invalidateLibrary(
  queryClient: QueryClient,
  ...libraries: readonly LibraryMediaView[]
): Promise<void> {
  const keys = [
    ...libraries.flatMap((media) => LIBRARY_KEYS[media]),
    queryKeys.librarySearchAll(),
    queryKeys.calendarAll(),
    queryKeys.home(),
    queryKeys.downloads(),
    queryKeys.activityAll(),
    queryKeys.blocklist(),
    queryKeys.rootFolders(),
    queryKeys.qualityProfiles(),
    queryKeys.cutoffPreview(),
  ];
  await Promise.all(keys.map((queryKey) => queryClient.invalidateQueries({ queryKey })));
}

function applyLibraryChange(queryClient: QueryClient, change: LibraryChange): void {
  // A library this build predates invalidates nothing.
  const media = libraryMediaOf(change.media_type);
  if (media === null) {
    return;
  }
  if (change.action === ACTION_REMOVED) {
    forgetInLookups(queryClient, { kind: REMOVED_KIND[media], id: change.id });
  }
  void invalidateLibrary(queryClient, media);
}

const TERMINAL_SCAN_STATES = new Set(["completed", "cancelled", "failed"]);

// A running frame over a finished view re-reads the status: it may be a scan another tab started.
// So does the frame that ends a run, which says neither when it ended nor why.
function applyScanProgress(queryClient: QueryClient, progress: ScanProgress): void {
  const prev = queryClient.getQueryData<ScanStatusView>(queryKeys.scanStatus());
  if (progress.state !== "running" || TERMINAL_SCAN_STATES.has(prev?.state ?? "")) {
    // Frames arrive faster than the read answers; cancelling would restart it
    // on every frame. invalidateQueries never rejects: a failed read lands in
    // the status query's error state.
    void queryClient.invalidateQueries(
      { queryKey: queryKeys.scanStatus() },
      { cancelRefetch: false },
    );
  } else {
    queryClient.setQueryData<ScanStatusView>(queryKeys.scanStatus(), {
      state: progress.state,
      total_seen: progress.total_seen,
      confident: progress.confident,
      needs_review: progress.needs_review,
      no_match: progress.no_match,
      tidied_albums: progress.tidied_albums,
      named_songs: progress.named_songs,
      naming: progress.naming,
      deferred: progress.deferred,
      waiting_on: progress.waiting_on,
      roots: progress.roots,
      started_at: prev?.started_at ?? null,
      finished_at: prev?.finished_at ?? null,
      error: prev?.error ?? null,
      updated_at: prev?.updated_at ?? null,
    });
  }
}

// The run's last frame re-reads the music lists, whose albums now carry its outcomes.
function applyMissingSearchProgress(queryClient: QueryClient, progress: MissingSearchProgress) {
  queryClient.setQueryData(queryKeys.missingSearch(), progress);
  if (progress.artists_done === progress.artists_total) {
    void invalidateLibrary(queryClient, "music");
  }
}

// Reads again what the frames of a lost connection could have told. The reads no frame moves
// are left alone: an open release list would ask every indexer again, a connection check would
// probe while a save still waits for cider's restart.
function catchUp(queryClient: QueryClient): void {
  // invalidateQueries never rejects: a failed read lands in its query's error state.
  void invalidateLibrary(queryClient, ...LIBRARY_MEDIA);
  void queryClient.invalidateQueries({ queryKey: queryKeys.scanStatus() });
  void queryClient.invalidateQueries({ queryKey: queryKeys.subtitles() });
  // The server tells a new socket of a search of everything missing that still runs, and
  // nothing of one that has ended.
  const search = queryClient.getQueryData<MissingSearchProgress>(queryKeys.missingSearch());
  if (search !== undefined && search.artists_done < search.artists_total) {
    void queryClient.resetQueries({ queryKey: queryKeys.missingSearch() });
  }
}

/**
 * The downloads of the last `queue.update` frame of cider's live connection, `null` before the
 * first. The connection is held until unmount and has the reads of the library its frames
 * change made again, all of them once a lost connection is back. With `enabled` false it is
 * never opened.
 */
export function useQueueSocket(enabled = true): QueueItemView[] | null {
  const queryClient = useQueryClient();
  const [items, setItems] = useState<QueueItemView[] | null>(null);

  useEffect(() => {
    if (!enabled) {
      return;
    }

    let unmounted = false;
    let socket: WebSocket | null = null;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let retryMs = RECONNECT_BASE_MS;
    let wasOpen = false;

    const scheduleReconnect = () => {
      if (!unmounted) {
        timer = setTimeout(connect, retryMs);
        retryMs = Math.min(retryMs * 2, RECONNECT_MAX_MS);
      }
    };

    const connect = () => {
      let ws: WebSocket;
      try {
        ws = new WebSocket(wsUrl(), [WS_MARKER]);
      } catch {
        scheduleReconnect();
        return;
      }
      socket = ws;
      ws.onopen = () => {
        retryMs = RECONNECT_BASE_MS;
        if (wasOpen) {
          catchUp(queryClient);
        }
        wasOpen = true;
      };
      ws.onmessage = (event) => {
        const parsed = parseServerEvent(event.data);
        if (parsed === null) {
          return;
        }
        if (parsed.kind === "queue") {
          setItems(parsed.items);
        } else if (parsed.kind === "library") {
          applyLibraryChange(queryClient, parsed.change);
        } else if (parsed.kind === "scan") {
          applyScanProgress(queryClient, parsed.progress);
        } else if (parsed.kind === "subtitles") {
          queryClient.setQueryData(queryKeys.subtitles(), parsed.view);
        } else {
          applyMissingSearchProgress(queryClient, parsed.progress);
        }
      };
      ws.onerror = () => ws.close();
      ws.onclose = scheduleReconnect;
    };

    connect();

    return () => {
      unmounted = true;
      if (timer) {
        clearTimeout(timer);
      }
      socket?.close();
    };
  }, [enabled, queryClient]);

  return items;
}
