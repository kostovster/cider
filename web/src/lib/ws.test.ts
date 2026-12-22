import { QueryClient, QueryClientProvider, useQuery } from "@tanstack/react-query";
import { renderHook } from "@testing-library/react";
import { act, createElement, type ReactNode } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { LibraryMediaView, ScanStatusView } from "@/lib/api";
import { queryKeys } from "@/lib/queryKeys";
import { invalidateLibrary, useQueueSocket } from "@/lib/ws";

interface StubSocket {
  close: ReturnType<typeof vi.fn>;
  onopen: (() => void) | null;
  onmessage: ((event: { data: string }) => void) | null;
  onerror: (() => void) | null;
  onclose: (() => void) | null;
}

const COMPLETED_SCAN: ScanStatusView = {
  state: "completed",
  total_seen: 450,
  confident: 412,
  needs_review: 38,
  no_match: 0,
  started_at: 1_700_000_000,
  finished_at: 1_700_000_500,
  error: null,
  updated_at: 1_700_000_500,
  deferred: 0,
  waiting_on: null,
  roots: [],
};

const RUNNING_SCAN: ScanStatusView = {
  state: "running",
  total_seen: 5,
  confident: 4,
  needs_review: 1,
  no_match: 0,
  started_at: 1_700_001_000,
  finished_at: null,
  error: null,
  updated_at: 1_700_001_010,
  deferred: 0,
  waiting_on: null,
  roots: [],
};

const TV_ROOT_WAITING: ScanStatusView["roots"][number] = {
  path: "/tv",
  media_type: "tv",
  walk: { phase: "waiting", waiting_for: null },
  done: 4,
  total: 9,
};

const RUNNING_FRAME = {
  type: "scan.progress",
  payload: {
    state: "running",
    total_seen: 3,
    confident: 2,
    needs_review: 1,
    no_match: 0,
    current_root: "/movies",
    current_unit: null,
    deferred: 0,
    waiting_on: null,
    roots: [],
  },
};

// The api key must NOT be sent in the subprotocol list — the only subprotocol is the `cider.v1` marker.
describe("useQueueSocket", () => {
  let ctor: ReturnType<typeof vi.fn>;
  // Instances captured from inside the constructor impl: `new` on a vi.fn
  // does not reliably surface the impl's return via mock.results.
  let sockets: StubSocket[];
  let queryClient: QueryClient;

  const wrapper = ({ children }: { children: ReactNode }) =>
    createElement(QueryClientProvider, { client: queryClient }, children);

  const renderSocket = (enabled?: boolean) =>
    renderHook(() => useQueueSocket(enabled), { wrapper });

  // An open scan panel: the socket plus an active scan-status observer that the
  // mount itself does not refetch.
  const renderScanStatus = (statusFn: () => Promise<ScanStatusView>) =>
    renderHook(
      () => {
        useQueueSocket();
        return useQuery({ queryKey: ["scan-status"], queryFn: statusFn, staleTime: Infinity });
      },
      { wrapper },
    );

  beforeEach(() => {
    sockets = [];
    ctor = vi.fn(function (this: unknown) {
      const socket: StubSocket = {
        close: vi.fn(),
        onopen: null,
        onmessage: null,
        onerror: null,
        onclose: null,
      };
      sockets.push(socket);
      return socket;
    });
    vi.stubGlobal("WebSocket", ctor);
    vi.useFakeTimers();
    queryClient = new QueryClient();
  });

  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  });

  const deliver = (payload: unknown) => {
    act(() => {
      sockets[0]?.onmessage?.({ data: JSON.stringify(payload) });
    });
  };

  it("does not construct a WebSocket while disabled", () => {
    const { result } = renderSocket(false);
    expect(ctor).not.toHaveBeenCalled();
    expect(result.current.status).toBe("closed");
  });

  it("constructs a WebSocket with the marker subprotocol only, no api key", () => {
    renderSocket();
    expect(ctor).toHaveBeenCalledOnce();
    const protocols = ctor.mock.calls[0]?.[1];
    expect(protocols).toEqual(["cider.v1"]);
  });

  it("invalidates the movie list caches on a library.update frame", () => {
    // An externally-added title must appear in an open list without a
    // manual reload — the socket nudges react-query to refetch.
    const invalidate = vi.spyOn(queryClient, "invalidateQueries");
    renderSocket();

    deliver({
      type: "library.update",
      payload: { media_type: "movies", action: "added", id: 42 },
    });

    expect(invalidate).toHaveBeenCalledWith({ queryKey: ["movies"] });
    expect(invalidate).toHaveBeenCalledWith({ queryKey: ["home"] });
  });

  it("marks Home and the changed library's open pages stale on a changed frame", () => {
    for (const queryKey of [["home"], ["movies", 7], ["series", 3], ["queue"]]) {
      queryClient.setQueryData(queryKey, {});
    }
    renderSocket();

    deliver({
      type: "library.update",
      payload: { media_type: "movies", action: "changed", id: 7 },
    });

    const stale = (queryKey: readonly unknown[]) =>
      queryClient.getQueryState(queryKey)?.isInvalidated ?? false;
    expect(
      [["home"], ["movies", 7], ["series", 3], ["queue"]].map(stale),
      "an import into movie 7 refreshes Home and the movie pages, nothing else",
    ).toEqual([true, true, false, false]);
  });

  it("invalidates series and calendar caches on a tv library.update", () => {
    const invalidate = vi.spyOn(queryClient, "invalidateQueries");
    renderSocket();

    deliver({
      type: "library.update",
      payload: { media_type: "tv", action: "removed", id: 7 },
    });

    expect(invalidate).toHaveBeenCalledWith({ queryKey: ["series"] });
    expect(invalidate).toHaveBeenCalledWith({ queryKey: ["calendar"] });
  });

  it("refreshes the library's search and the calendar on a movie or music library.update", () => {
    const invalidate = vi.spyOn(queryClient, "invalidateQueries");
    renderSocket();

    for (const media_type of ["movies", "music"]) {
      deliver({ type: "library.update", payload: { media_type, action: "changed", id: 7 } });
    }

    expect(invalidate.mock.calls.map(([filters]) => filters?.queryKey)).toEqual([
      ["movies"],
      ["library-search"],
      ["calendar"],
      ["home"],
      ["quality-profiles"],
      ["artists"],
      ["albums"],
      ["library-search"],
      ["calendar"],
      ["home"],
      ["quality-profiles"],
    ]);
  });

  it.each(["movies", "tv", "music"])(
    "re-reads the quality profiles, whose title counts a %s change moves",
    (media_type) => {
      const invalidate = vi.spyOn(queryClient, "invalidateQueries");
      renderSocket();

      deliver({ type: "library.update", payload: { media_type, action: "added", id: 7 } });

      expect(invalidate).toHaveBeenCalledWith({ queryKey: ["quality-profiles"] });
    },
  );

  it("ignores a library.update for an unknown media type", () => {
    const invalidate = vi.spyOn(queryClient, "invalidateQueries");
    renderSocket();

    deliver({
      type: "library.update",
      payload: { media_type: "books", action: "added", id: 1 },
    });

    expect(invalidate).not.toHaveBeenCalled();
  });

  it("still surfaces queue.update items alongside library handling", () => {
    const { result } = renderSocket();

    deliver({ type: "queue.update", payload: [] });

    expect(result.current.items).toEqual([]);
  });

  it("folds a scan.progress frame into the scan-status cache", () => {
    // The frame is an accelerant over the status poll — its counters land
    // in the polled query's cache so an open scan panel advances between polls.
    renderSocket();

    deliver({
      type: "scan.progress",
      payload: {
        state: "running",
        total_seen: 412,
        confident: 374,
        needs_review: 38,
        no_match: 0,
        current_root: "/movies",
        current_unit: "Arrival (2016)",
        deferred: 0,
        waiting_on: null,
        roots: [],
      },
    });

    expect(queryClient.getQueryData(["scan-status"])).toMatchObject({
      state: "running",
      total_seen: 412,
      needs_review: 38,
    });
  });

  it("carries the deferral state of a scan waiting on a provider", () => {
    // Frozen counters alone read as a hung scan; the deferral pair is what
    // tells the operator the run is alive and waiting on a provider.
    renderSocket();

    deliver({
      type: "scan.progress",
      payload: {
        state: "running",
        total_seen: 12,
        confident: 7,
        needs_review: 4,
        no_match: 1,
        current_root: "/tv",
        current_unit: "Show (2019)",
        deferred: 3,
        waiting_on: "series metadata provider: metadata provider rate limited",
        roots: [TV_ROOT_WAITING],
      },
    });

    expect(queryClient.getQueryData(["scan-status"])).toMatchObject({
      deferred: 3,
      waiting_on: "series metadata provider: metadata provider rate limited",
      roots: [TV_ROOT_WAITING],
    });
  });

  it("preserves the run's timestamps the frame omits", () => {
    queryClient.setQueryData(["scan-status"], {
      state: "running",
      total_seen: 10,
      confident: 8,
      needs_review: 2,
      no_match: 0,
      started_at: 1_700_000_000,
      finished_at: null,
      error: null,
      updated_at: 1_700_000_050,
    });
    renderSocket();

    deliver({
      type: "scan.progress",
      payload: {
        state: "running",
        total_seen: 40,
        confident: 30,
        needs_review: 8,
        no_match: 2,
        current_root: "/tv",
        current_unit: null,
      },
    });

    expect(queryClient.getQueryData(["scan-status"])).toMatchObject({
      total_seen: 40,
      started_at: 1_700_000_000,
    });
  });

  it("ignores a stale running frame that lands after a terminal state", () => {
    queryClient.setQueryData(["scan-status"], {
      state: "completed",
      total_seen: 450,
      confident: 412,
      needs_review: 38,
      no_match: 0,
      started_at: 1_700_000_000,
      finished_at: 1_700_000_500,
      error: null,
      updated_at: 1_700_000_500,
    });
    renderSocket();

    deliver({
      type: "scan.progress",
      payload: {
        state: "running",
        total_seen: 300,
        confident: 260,
        needs_review: 30,
        no_match: 10,
        current_root: "/movies",
        current_unit: null,
      },
    });

    expect(queryClient.getQueryData(["scan-status"])).toMatchObject({
      state: "completed",
      total_seen: 450,
    });
  });

  it("re-reads the scan status when a running frame lands over a completed view, so a scan started in another tab shows", async () => {
    queryClient.setQueryData(["scan-status"], COMPLETED_SCAN);
    const statusFn = vi.fn(() => Promise.resolve(RUNNING_SCAN));
    renderScanStatus(statusFn);

    deliver(RUNNING_FRAME);
    deliver(RUNNING_FRAME);

    await vi.waitFor(() =>
      expect(
        queryClient.getQueryData(["scan-status"]),
        "the re-read status replaces the finished view",
      ).toEqual(RUNNING_SCAN),
    );
    expect(statusFn, "one status read for a burst of frames").toHaveBeenCalledOnce();
  });

  it("keeps the completed view when the re-read status is still completed (a stale frame)", async () => {
    queryClient.setQueryData(["scan-status"], COMPLETED_SCAN);
    const statusFn = vi.fn(() => Promise.resolve(COMPLETED_SCAN));
    renderScanStatus(statusFn);

    deliver(RUNNING_FRAME);

    await vi.waitFor(() =>
      expect(statusFn, "the frame re-reads the status").toHaveBeenCalledOnce(),
    );
    await vi.waitFor(() =>
      expect(
        queryClient.getQueryState(["scan-status"])?.fetchStatus,
        "the re-read has settled",
      ).toBe("idle"),
    );
    expect(
      queryClient.getQueryData(["scan-status"]),
      "a stale frame leaves the finished view",
    ).toEqual(COMPLETED_SCAN);
  });

  it("does not touch queue items or invalidate lists on a scan.progress frame", () => {
    const invalidate = vi.spyOn(queryClient, "invalidateQueries");
    const { result } = renderSocket();

    deliver({
      type: "scan.progress",
      payload: {
        state: "running",
        total_seen: 1,
        confident: 1,
        needs_review: 0,
        no_match: 0,
        current_root: null,
        current_unit: null,
      },
    });

    expect(result.current.items).toBeNull();
    expect(invalidate).not.toHaveBeenCalled();
  });
  it("writes a missing_search.progress frame to the run's query data, lists untouched", () => {
    const invalidate = vi.spyOn(queryClient, "invalidateQueries");
    renderSocket();
    const progress = {
      artists_total: 106,
      artists_done: 12,
      tally: {
        considered: 30,
        grabbed: 4,
        rejected: 0,
        unmatched: 0,
        unreached: 2,
        errored: 1,
      },
    };

    deliver({ type: "missing_search.progress", payload: progress });

    expect(queryClient.getQueryData(["missing-search"])).toEqual(progress);
    expect(invalidate).not.toHaveBeenCalled();
  });

  it("re-reads the music lists and Home on the run's last frame", () => {
    const invalidate = vi.spyOn(queryClient, "invalidateQueries");
    renderSocket();

    deliver({
      type: "missing_search.progress",
      payload: {
        artists_total: 2,
        artists_done: 2,
        tally: {
          considered: 3,
          grabbed: 1,
          rejected: 0,
          unmatched: 0,
          unreached: 0,
          errored: 0,
        },
      },
    });

    expect(invalidate).toHaveBeenCalledWith({ queryKey: ["artists"] });
    expect(invalidate).toHaveBeenCalledWith({ queryKey: ["albums"] });
    expect(invalidate).toHaveBeenCalledWith({ queryKey: ["home"] });
  });
});

describe("invalidateLibrary", () => {
  const QUERIES = {
    movie: queryKeys.movie(7),
    episodes: queryKeys.seriesEpisodes(3),
    artist: queryKeys.artist(5),
    albumFiles: queryKeys.albumFiles(9),
    calendar: queryKeys.calendarEntries({ start: "2026-12-01", end: "2026-12-29" }),
    home: queryKeys.home(),
    profiles: queryKeys.qualityProfiles(),
    moviePicker: queryKeys.releasePicker.movie(7),
    albumPicker: queryKeys.releasePicker.album(5, 9),
    rootFolders: queryKeys.rootFolders(),
  };

  async function staleAfter(media: LibraryMediaView): Promise<string[]> {
    const queryClient = new QueryClient();
    for (const key of Object.values(QUERIES)) {
      queryClient.setQueryData(key, "read");
    }
    await invalidateLibrary(queryClient, media);
    return Object.entries(QUERIES)
      .filter(([, key]) => queryClient.getQueryState(key)?.isInvalidated)
      .map(([name]) => name);
  }

  it.each([
    ["movies", ["movie"]],
    ["tv", ["episodes"]],
    ["music", ["artist", "albumFiles"]],
  ] as const)(
    "marks %s's own pages, the calendar, Home and the profiles stale, never an open release search",
    async (media, own) => {
      expect(await staleAfter(media)).toEqual([...own, "calendar", "home", "profiles"]);
    },
  );
});
