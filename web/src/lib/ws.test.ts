import {
  QueryClient,
  QueryClientProvider,
  useQueries,
  useQuery,
  type QueryKey,
} from "@tanstack/react-query";
import { renderHook } from "@testing-library/react";
import { act, createElement, type ReactNode } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { LibraryMediaView, ScanStatusView } from "@/lib/api";
import { LIBRARY_MEDIA } from "@/lib/libraryMedia";
import { queryKeys } from "@/lib/queryKeys";
import { invalidateLibrary, useQueueSocket } from "@/lib/ws";
import { DUNE } from "@/test/add-title";
import { makeSubtitles, makeSubtitlesWorking } from "@/test/fixtures";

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
  tidied_albums: 0,
  named_songs: 0,
  naming: null,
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
  tidied_albums: 0,
  named_songs: 0,
  naming: null,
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
    expect(result.current).toBeNull();
  });

  it("renders its readers again for a queue frame alone, not as the socket opens, drops or comes back", () => {
    const seen: unknown[] = [];
    renderHook(() => seen.push(useQueueSocket()), { wrapper });

    act(() => sockets[0]?.onopen?.());
    act(() => sockets[0]?.onclose?.());
    act(() => {
      vi.runOnlyPendingTimers();
    });
    act(() => sockets[1]?.onopen?.());
    act(() => sockets[1]?.onmessage?.({ data: '{"type":"queue.update","payload":[]}' }));

    expect(seen).toEqual([null, []]);
  });

  it("constructs a WebSocket with the marker subprotocol only, no api key", () => {
    renderSocket();
    expect(ctor).toHaveBeenCalledOnce();
    const protocols: unknown = ctor.mock.calls[0]?.[1];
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
    for (const queryKey of [["home"], ["movies", 7], ["series", 3], ["indexers"]]) {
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
      [["home"], ["movies", 7], ["series", 3], ["indexers"]].map(stale),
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

  it("offers a title another page deleted for adding again, and keeps a changed one", () => {
    const key = queryKeys.movieLookup("dune");
    queryClient.setQueryData(key, [{ ...DUNE, library: { id: 7, held: true } }]);
    renderSocket();
    const frame = (action: string) => ({
      type: "library.update",
      payload: { media_type: "movies", action, id: 7 },
    });

    deliver(frame("changed"));
    const changed = queryClient.getQueryData(key);
    deliver(frame("removed"));

    expect([changed, queryClient.getQueryData(key)]).toEqual([
      [{ ...DUNE, library: { id: 7, held: true } }],
      [{ ...DUNE, library: null }],
    ]);
  });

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

    expect(result.current).toEqual([]);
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
        tidied_albums: 7,
        named_songs: 80,
        naming: { done: 95, total: 14_000 },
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
      tidied_albums: 7,
      named_songs: 80,
      naming: { done: 95, total: 14_000 },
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

  it("re-reads the status on the frame that ends a run, which does not say when it ended", async () => {
    queryClient.setQueryData(["scan-status"], RUNNING_SCAN);
    const statusFn = vi.fn(() => Promise.resolve(COMPLETED_SCAN));
    renderScanStatus(statusFn);

    deliver({ ...RUNNING_FRAME, payload: { ...RUNNING_FRAME.payload, state: "completed" } });

    await vi.waitFor(() =>
      expect(
        queryClient.getQueryData(["scan-status"]),
        "the finished run shows whole, its end time too",
      ).toEqual(COMPLETED_SCAN),
    );
    expect(statusFn, "one status read").toHaveBeenCalledOnce();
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

    expect(result.current).toBeNull();
    expect(invalidate).not.toHaveBeenCalled();
  });

  it("shows a subtitles.progress frame as the counts just read, lists untouched", () => {
    const invalidate = vi.spyOn(queryClient, "invalidateQueries");
    queryClient.setQueryData(queryKeys.subtitles(), makeSubtitles());
    renderSocket();

    deliver({ type: "subtitles.progress", payload: makeSubtitlesWorking() });

    expect(queryClient.getQueryData(queryKeys.subtitles())).toEqual(makeSubtitlesWorking());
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

  describe("a connection that is lost and comes back", () => {
    const comeBack = async () => {
      act(() => sockets[0]?.onclose?.());
      act(() => {
        vi.advanceTimersByTime(1000);
      });
      await act(async () => {
        sockets[1]?.onopen?.();
        await vi.advanceTimersByTimeAsync(0);
      });
    };

    it("has what the page shows of the library, the scan and the subtitles read again, once, where a first one reads nothing", async () => {
      const shown = {
        artists: queryKeys.artists(),
        home: queryKeys.home(),
        movies: queryKeys.movies(),
        releases: queryKeys.releasePicker.movie(4),
        scan: queryKeys.scanStatus(),
        series: queryKeys.seriesList(),
        subtitles: queryKeys.subtitles(),
      };
      const reads: string[] = [];
      renderHook(
        () => {
          useQueueSocket();
          useQueries({
            queries: Object.entries(shown).map(([name, queryKey]) => ({
              queryKey,
              queryFn: () => {
                reads.push(name);
                return Promise.resolve(name);
              },
              initialData: name,
              staleTime: Infinity,
            })),
          });
        },
        { wrapper },
      );

      await act(async () => {
        sockets[0]?.onopen?.();
        await vi.advanceTimersByTimeAsync(0);
      });
      expect(reads, "the page was read as it opened").toEqual([]);

      await comeBack();

      expect(reads.sort(), "an open release list asks every indexer and is left alone").toEqual([
        "artists",
        "home",
        "movies",
        "scan",
        "series",
        "subtitles",
      ]);
    });

    it.each([
      { name: "forgets a search of everything missing that ran", artists_done: 12, kept: false },
      { name: "keeps how a search of everything missing ended", artists_done: 106, kept: true },
    ])("$name", async ({ artists_done, kept }) => {
      const progress = {
        artists_total: 106,
        artists_done,
        tally: {
          considered: 30,
          grabbed: 4,
          rejected: 0,
          unmatched: 0,
          unreached: 2,
          errored: 1,
        },
      };
      renderSocket();
      act(() => sockets[0]?.onopen?.());
      deliver({ type: "missing_search.progress", payload: progress });

      await comeBack();

      expect(queryClient.getQueryData(queryKeys.missingSearch())).toEqual(
        kept ? progress : undefined,
      );
    });
  });
});

describe("invalidateLibrary", () => {
  // Every read of the admin app. `lookups` only names the four of them again, by their kind.
  const { lookups: _lookups, releasePicker, ...plain } = queryKeys;
  const keys: ((...args: never[]) => QueryKey)[] = [
    ...Object.values(plain),
    ...Object.values(releasePicker),
  ];
  const READS = keys.map((key) => key(...([1, 2] as never[])));

  // What no change to a title moves, or what keeps to a rhythm of its own. A new key that
  // belongs to neither goes into `invalidateLibrary`.
  const LEFT_ALONE = new Set([
    "admin-requests", // polls
    "bootstrap-status",
    "browse-settings",
    "calendar-tokens",
    "cleanup-accounts",
    "cleanup-runs",
    "cleanup-settings",
    "connection-check",
    "download-clients", // polls
    "fs-browse",
    "indexers",
    "jellyfin-settings",
    "library-settings",
    "manual-cleanup-run",
    "me",
    "metadata-profiles",
    "metadata-settings",
    "missing-search",
    "movie-lookup", // the lookups ask TMDB and MusicBrainz
    "series-lookup",
    "artist-lookup",
    "album-lookup",
    "my-sessions",
    "plex-settings",
    "reconcile-settings",
    "release-picker", // searches every indexer
    "scan-review",
    "scan-status",
    "security-status",
    "setup-status",
    "subtitle-settings",
    "subtitles", // the loop's own frame moves it
    "user-keys",
    "users",
    "version",
    "webhooks",
    "webhooks-settings",
  ]);

  async function rereadAfter(media: LibraryMediaView): Promise<Set<unknown>> {
    const queryClient = new QueryClient();
    for (const key of READS) {
      queryClient.setQueryData(key, "read");
    }
    await invalidateLibrary(queryClient, media);
    return new Set(
      READS.filter((key) => queryClient.getQueryState(key)?.isInvalidated).map(([root]) => root),
    );
  }

  it("re-reads every read a title's change moves, and no other", async () => {
    const reread = new Set<unknown>();
    for (const media of LIBRARY_MEDIA) {
      (await rereadAfter(media)).forEach((root) => reread.add(root));
    }
    const left = new Set(READS.map(([root]) => root).filter((root) => !reread.has(root)));
    expect(left).toEqual(LEFT_ALONE);
  });

  it.each([
    ["movies", ["movies"]],
    ["tv", ["series"]],
    ["music", ["artists", "albums"]],
  ] as const)("re-reads the pages of %s alone", async (media, own) => {
    const pages = ["movies", "series", "artists", "albums"];
    const reread = await rereadAfter(media);
    expect(pages.filter((page) => reread.has(page))).toEqual(own);
  });
});
