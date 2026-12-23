import { useEffect, useState } from "react";

import { useQueryClient, type QueryClient, type QueryKey } from "@tanstack/react-query";
import { z } from "zod";

import type {
  LibraryMediaView,
  MissingSearchProgress,
  QueueItemView,
  ScanStatusView,
} from "@/lib/api";
import { libraryMediaOf } from "@/lib/libraryMedia";
import { forgetInLookups, REMOVED_KIND } from "@/lib/lookups";
import { queryKeys } from "@/lib/queryKeys";

const WS_MARKER = "cider.v1";
const EVENT_QUEUE_UPDATE = "queue.update";
const EVENT_LIBRARY_UPDATE = "library.update";
const ACTION_REMOVED = "removed";
const EVENT_SCAN_PROGRESS = "scan.progress";
const EVENT_MISSING_SEARCH_PROGRESS = "missing_search.progress";
const RECONNECT_BASE_MS = 1000;
const RECONNECT_MAX_MS = 30000;

export type SocketStatus = "connecting" | "open" | "closed";

export interface QueueSocket {
  items: QueueItemView[] | null;
  status: SocketStatus;
}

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
  "state" | "total_seen" | "confident" | "needs_review" | "no_match" | "deferred" | "roots"
> & {
  waiting_on: string | null;
  current_root: string | null;
  current_unit: string | null;
};

type ServerEvent =
  | { kind: "queue"; items: QueueItemView[] }
  | { kind: "library"; change: LibraryChange }
  | { kind: "scan"; progress: ScanProgress }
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
  const event = message as { type?: unknown; payload?: unknown };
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
 * Re-reads what a change to one of `media`'s titles can move: that library's
 * lists and pages, the search over the library, the calendar, Home, Downloads, the
 * blocklist, the root folders' free space and the settings that count titles. Never
 * rejects: a failed re-read lands in that query's error state.
 */
export async function invalidateLibrary(
  queryClient: QueryClient,
  media: LibraryMediaView,
): Promise<void> {
  const keys = [
    ...LIBRARY_KEYS[media],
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
function applyScanProgress(queryClient: QueryClient, progress: ScanProgress): void {
  const prev = queryClient.getQueryData<ScanStatusView>(queryKeys.scanStatus());
  if (progress.state === "running" && TERMINAL_SCAN_STATES.has(prev?.state ?? "")) {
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

/**
 * Subscribes to the `/ws` live-event channel. The socket authenticates by the
 * same-origin `cider_session` cookie, which the browser sends on the WebSocket
 * upgrade automatically — so the only subprotocol is the `cider.v1` marker.
 * Reconnects with exponential backoff until unmount.
 *
 * `queue.update` frames feed the returned `items`; `library.update` frames
 * invalidate the changed library's react-query list caches so an open list
 * reflects an external add/remove without a manual reload.
 *
 * `enabled` gates whether the socket connects at all (default `true`). The
 * shell passes `false` until identity resolves, so the socket never opens —
 * nor enters the backoff loop — behind the auth screen.
 */
export function useQueueSocket(enabled = true): QueueSocket {
  const queryClient = useQueryClient();
  const [items, setItems] = useState<QueueItemView[] | null>(null);
  const [status, setStatus] = useState<SocketStatus>(enabled ? "connecting" : "closed");

  useEffect(() => {
    if (!enabled) {
      setStatus("closed");
      return;
    }

    let unmounted = false;
    let socket: WebSocket | null = null;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let retryMs = RECONNECT_BASE_MS;

    const scheduleReconnect = () => {
      setStatus("closed");
      if (!unmounted) {
        timer = setTimeout(connect, retryMs);
        retryMs = Math.min(retryMs * 2, RECONNECT_MAX_MS);
      }
    };

    const connect = () => {
      setStatus("connecting");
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
        setStatus("open");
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

  return { items, status };
}
