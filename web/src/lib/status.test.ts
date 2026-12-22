import { describe, expect, it } from "vitest";

import type {
  AdminRequestView,
  HardlinkStateView,
  LibraryState,
  RootFolderView,
  ScanRootView,
  SearchResultView,
  TrackView,
} from "@/lib/api";
import type { MovieCardView } from "@/lib/requestApi";
import { EMPTY_ROOT_FOLDER } from "@/test/fixtures";
import {
  albumChip,
  artistChip,
  BLOCKLISTED,
  CANT_EDIT,
  closedSeriesChip,
  connectionChip,
  DISABLED,
  episodeChip,
  factChip,
  hardlinkChip,
  healthChip,
  KEEPS_ITS_FILE,
  libraryChip,
  portalChip,
  portalSeasonChip,
  probeChip,
  REFUSED,
  releaseDayChip,
  requestLine,
  rootFolderChip,
  scanChip,
  skippedFolders,
  seriesChip,
  sitOutChip,
  stoppedWatchingText,
  type ChipStatus,
} from "@/lib/status";

describe("stoppedWatchingText", () => {
  it("says when cider stopped watching and why", () => {
    const oct1 = new Date(2026, 9, 1, 9).toISOString();
    const now = new Date(2026, 9, 2, 12).getTime();

    expect(stoppedWatchingText(oct1, now)).toBe("Stopped watching on 1 Oct: best quality reached");
  });
});

const word = (status: ChipStatus | null) =>
  status === null ? null : { tone: status.tone, word: status.word };

describe("libraryChip", () => {
  // `satisfies` makes a state the server adds without a row here fail to compile.
  const SERVED = {
    available: { tone: "available", word: "Available" },
    missing: { tone: "missing", word: "Missing" },
    downloading: { tone: "downloading", word: "Downloading" },
    upcoming: { tone: "upcoming", word: "Upcoming" },
    optional: { tone: "off", word: "Optional" },
  } as const satisfies Record<LibraryState | TrackView["state"], unknown>;

  it.each(Object.entries(SERVED))(
    "maps the served %s state to its tone and word",
    (state, expected) => {
      expect(word(libraryChip(state as keyof typeof SERVED))).toEqual(expected);
    },
  );

  it("adds the percent to a downloading state's word", () => {
    expect(word(libraryChip("downloading", { progress: 0.624 }))).toEqual({
      tone: "downloading",
      word: "Downloading 62%",
    });
  });

  it("adds no percent to a state that is not downloading", () => {
    expect(word(libraryChip("missing", { progress: 0.5 }))).toEqual({
      tone: "missing",
      word: "Missing",
    });
  });

  it("keeps the state's tone under a word of the screen's own", () => {
    expect(word(libraryChip("available", { word: "Have · 1080p", progress: 0.3 }))).toEqual({
      tone: "available",
      word: "Have · 1080p",
    });
  });
});

describe("artistChip", () => {
  const SERVED = {
    available: { tone: "available", word: "Complete" },
    missing: { tone: "missing", word: "3 incomplete" },
    downloading: { tone: "downloading", word: "Downloading 40%" },
    upcoming: { tone: "upcoming", word: "Upcoming" },
  } as const satisfies Record<LibraryState, unknown>;

  it.each(Object.entries(SERVED))("words a monitored %s artist", (state, expected) => {
    const chip = artistChip(
      { state: state as LibraryState, monitored: true },
      { incomplete: 3, progress: 0.4 },
    );
    expect(word(chip)).toEqual(expected);
  });

  it("reads Unmonitored, hollow, whatever the state of an artist with no monitored album", () => {
    expect(
      word(artistChip({ state: "missing", monitored: false }, { incomplete: 2, progress: null })),
    ).toEqual({ tone: "off", word: "Unmonitored" });
  });
});

describe("albumChip", () => {
  const counts = { have_track_count: 1234, track_count: 2000 };
  const SERVED = {
    available: { tone: "available", word: "Complete" },
    missing: { tone: "missing", word: "1,234 of 2,000 tracks" },
    downloading: { tone: "downloading", word: "Downloading" },
    upcoming: { tone: "upcoming", word: "Upcoming" },
  } as const satisfies Record<LibraryState, unknown>;

  it.each(Object.entries(SERVED))("words a monitored %s album", (state, expected) => {
    expect(word(albumChip({ state: state as LibraryState, monitored: true, ...counts }))).toEqual(
      expected,
    );
  });

  it("reads Unmonitored for an unmonitored album, even one without files", () => {
    expect(word(albumChip({ state: "missing", monitored: false, ...counts }))).toEqual({
      tone: "off",
      word: "Unmonitored",
    });
  });
});

describe("seriesChip", () => {
  const SERVED = {
    available: { tone: "available", word: "Available" },
    missing: { tone: "missing", word: "1,203 missing" },
    downloading: { tone: "downloading", word: "Downloading 40%" },
    upcoming: { tone: "upcoming", word: "Upcoming" },
  } as const satisfies Record<LibraryState, unknown>;

  it.each(Object.entries(SERVED))("words a monitored %s series", (state, expected) => {
    expect(
      word(
        seriesChip(
          { state: state as LibraryState, monitored: true, missing_episodes: 1203 },
          { progress: 0.4 },
        ),
      ),
    ).toEqual(expected);
  });

  it("reads Unmonitored for an unmonitored series", () => {
    expect(
      word(
        seriesChip({ state: "missing", monitored: false, missing_episodes: 3 }, { progress: null }),
      ),
    ).toEqual({ tone: "off", word: "Unmonitored" });
  });
});

describe("episodeChip", () => {
  it.each([
    [
      { state: "available", monitored: false, has_file: true },
      { tone: "available", word: "Available" },
    ],
    [
      { state: "missing", monitored: true, has_file: false },
      { tone: "missing", word: "Missing" },
    ],
    [
      { state: "upcoming", monitored: true, has_file: false },
      { tone: "upcoming", word: "Upcoming" },
    ],
    [
      { state: "missing", monitored: false, has_file: false },
      { tone: "off", word: "Not monitored" },
    ],
    [
      { state: "upcoming", monitored: false, has_file: false },
      { tone: "off", word: "Not monitored" },
    ],
  ] as const)("words %o as %o", (episode, expected) => {
    expect(word(episodeChip(episode))).toEqual(expected);
  });
});

describe("releaseDayChip", () => {
  const nowMs = Date.parse("2026-11-16T12:00:00");

  it("dates the day searching starts on the upcoming tone, and an undated gate off", () => {
    expect(releaseDayChip({ release: "digital", opens_at: "2026-12-03T12:00:00" }, nowMs)).toEqual({
      tone: "upcoming",
      word: "3 Dec",
    });
    expect(releaseDayChip({ release: "digital", opens_at: "2027-01-06T12:00:00" }, nowMs)).toEqual({
      tone: "upcoming",
      word: "6 Jan",
    });
    expect(releaseDayChip({ release: null, opens_at: null }, nowMs)).toEqual({
      tone: "off",
      word: "No date",
    });
  });
});

describe("portalChip", () => {
  const SERVED = {
    have: { tone: "available", word: "In library" },
    partial: { tone: "available", word: "In library" },
    downloading: { tone: "downloading", word: "Downloading" },
    requested: { tone: "upcoming", word: "Requested" },
    in_library: { tone: "upcoming", word: "Coming" },
    missing: null,
  } as const satisfies Record<MovieCardView["state"], unknown>;

  it.each(Object.entries(SERVED))("maps the served %s state", (state, expected) => {
    expect(
      word(portalChip({ state: state as keyof typeof SERVED, requested_by_me: false })),
    ).toEqual(expected);
  });

  it("says You requested for the caller's own request", () => {
    expect(word(portalChip({ state: "requested", requested_by_me: true }))).toEqual({
      tone: "upcoming",
      word: "You requested",
    });
  });

  it("adds the live percent to Downloading only", () => {
    expect(
      word(portalChip({ state: "downloading", requested_by_me: false, download_progress: 0.62 })),
    ).toEqual({ tone: "downloading", word: "Downloading 62%" });
    expect(
      word(portalChip({ state: "partial", requested_by_me: false, download_progress: 0.62 })),
    ).toEqual({ tone: "available", word: "In library" });
  });
});

describe("closedSeriesChip", () => {
  it.each([
    ["have", { tone: "available", word: "In library" }],
    ["partial", { tone: "available", word: "In library" }],
    ["downloading", { tone: "downloading", word: "Downloading" }],
    ["requested", { tone: "upcoming", word: "Requested" }],
    ["in_library", { tone: "upcoming", word: "Coming" }],
    ["missing", { tone: "upcoming", word: "Coming" }],
  ] as const)("reads the served %s state", (state, expected) => {
    expect(word(closedSeriesChip({ state, requested_by_me: false }))).toEqual(expected);
  });

  it("says You requested for the caller's own request", () => {
    expect(word(closedSeriesChip({ state: "requested", requested_by_me: true }))).toEqual({
      tone: "upcoming",
      word: "You requested",
    });
  });

  it("adds the live percent to Downloading", () => {
    expect(
      word(
        closedSeriesChip({ state: "downloading", requested_by_me: false, download_progress: 0.4 }),
      ),
    ).toEqual({ tone: "downloading", word: "Downloading 40%" });
  });
});

describe("portalSeasonChip", () => {
  it.each([
    [
      { downloaded: true, requested: true, wanted: true },
      { tone: "available", word: "Downloaded" },
    ],
    [
      { downloaded: false, requested: true, wanted: true },
      { tone: "upcoming", word: "Requested" },
    ],
    [
      { downloaded: false, requested: false, wanted: true },
      { tone: "upcoming", word: "Coming" },
    ],
    [{ downloaded: false, requested: false, wanted: false }, null],
  ] as const)("maps the season %o", (season, expected) => {
    expect(word(portalSeasonChip(season))).toEqual(expected);
  });
});

describe("healthChip", () => {
  it.each([
    ["healthy", { tone: "available", word: "Healthy" }],
    ["unhealthy", { tone: "failed", word: "Unhealthy" }],
    [null, { tone: "off", word: "Unknown" }],
    [undefined, { tone: "off", word: "Unknown" }],
    ["degraded", { tone: "missing", word: "Degraded" }],
  ] as const)("maps the served health %s", (health, expected) => {
    expect(word(healthChip(health))).toEqual(expected);
  });
});

describe("sitOutChip", () => {
  it.each([
    ["rate_limited", { tone: "missing", word: "Slowed down" }],
    ["timed_out", { tone: "failed", word: "Benched" }],
    ["challenged", { tone: "missing", word: "Parked" }],
    ["auth_refused", { tone: "failed", word: "Login refused" }],
    ["unreachable", { tone: "failed", word: "Unreachable" }],
    ["malformed", { tone: "failed", word: "Unreadable" }],
    ["failed", { tone: "failed", word: "Unhealthy" }],
    ["blocked", { tone: "failed", word: "Not allowed" }],
  ] as const)("maps a run of %s", (cause, expected) => {
    expect(word(sitOutChip(cause))).toEqual(expected);
  });
});

describe("probeChip", () => {
  it.each([
    [
      { ok: true, message: "Connected." },
      { tone: "available", word: "Connected." },
    ],
    [
      { ok: false, message: "Connection failed.", detail: "timed out" },
      { tone: "failed", word: "Connection failed." },
    ],
    [
      { ok: false, tone: "slowed", message: "Slowed down by the site." },
      { tone: "missing", word: "Slowed down by the site." },
    ],
  ] as const)("puts the probe's message on its tone", (result, expected) => {
    expect(word(probeChip(result))).toEqual(expected);
  });
});

describe("hardlinkChip", () => {
  it.each([
    ["linked", { tone: "available", word: "Hardlinks" }, "Hardlinks"],
    ["copies", { tone: "missing", word: "Imports copy" }, "Copies"],
    ["copies_accepted", { tone: "off", word: "Copies accepted" }, "Accepted"],
    ["untested", { tone: "off", word: "Not tested" }, "Not tested"],
  ] as const)("maps the served state %s, and its short word", (state, expected, short) => {
    expect([word(hardlinkChip(state)), hardlinkChip(state, { short: true }).word]).toEqual([
      expected,
      short,
    ]);
  });
});

describe("rootFolderChip", () => {
  const nowMs = Date.parse("2026-11-13T18:00:00");
  const folder = (states: HardlinkStateView[], accepted: number | null = null): RootFolderView => ({
    ...EMPTY_ROOT_FOLDER,
    id: 3,
    path: "/music",
    media_type: "music",
    created_at: 1_762_000_000,
    copies_accepted_at: accepted,
    hardlink: states.map((state, i) => ({
      client: `client ${i}`,
      state,
      downloads: "/downloads",
      reason: state === "untested" ? "permission denied" : null,
    })),
  });

  it("names the root by its worst check", () => {
    expect(
      [
        folder(["linked", "linked"]),
        folder(["linked", "copies", "untested"]),
        folder(["linked", "untested"]),
      ].map((root) => word(rootFolderChip(root, { nowMs }))),
    ).toEqual([
      { tone: "available", word: "Hardlinks" },
      { tone: "missing", word: "Imports copy" },
      { tone: "off", word: "Not tested" },
    ]);
  });

  it("dates accepted copies", () => {
    const accepted = Date.parse("2026-11-11T09:00:00") / 1000;
    expect(
      word(rootFolderChip(folder(["copies_accepted", "linked"], accepted), { nowMs })),
    ).toEqual({
      tone: "off",
      word: "Copies, accepted 11 Nov",
    });
  });

  it("leaves the acceptance day out of an undated chip", () => {
    const accepted = Date.parse("2026-11-11T09:00:00") / 1000;
    expect(
      word(rootFolderChip(folder(["copies_accepted"], accepted), { dated: false, nowMs })),
    ).toEqual({ tone: "off", word: "Copies accepted" });
  });

  it("says that a root is gone or closed to cider in place of how imports land", () => {
    expect(
      (["missing", "refused"] as const).map((state) =>
        word(rootFolderChip({ ...folder(["linked"]), state }, { nowMs })),
      ),
    ).toEqual([
      { tone: "failed", word: "Not found" },
      { tone: "failed", word: "No access" },
    ]);
  });

  it("has no chip before a check covers the root", () => {
    expect(rootFolderChip(folder([]), { nowMs })).toBeNull();
  });
});

describe("scanChip", () => {
  it.each([
    ["completed", { tone: "available", word: "Completed" }],
    ["running", { tone: "downloading", word: "Running" }],
    ["paused", { tone: "missing", word: "Paused" }],
    ["cancelled", { tone: "off", word: "Cancelled" }],
    ["failed", { tone: "failed", word: "Failed" }],
    ["idle", { tone: "off", word: "Not run yet" }],
  ] as const)("maps the scan state %s", (state, expected) => {
    expect(word(scanChip({ state, roots: [] }))).toEqual(expected);
  });

  it("throws on a state the server never serves", () => {
    expect(() => scanChip({ state: "stalled", roots: [] })).toThrow("unknown scan state: stalled");
  });

  const skipped = (
    phase: "not_found" | "no_access",
    path: string,
    seen: Pick<ScanRootView, "done" | "total"> = { done: 0, total: null },
  ): ScanRootView => ({ path, media_type: "movies", walk: { phase }, ...seen });

  it.each([
    [
      [skipped("not_found", "/movies")],
      "Folder not found",
      "/movies was not found, so it was not scanned.",
    ],
    [
      [skipped("no_access", "/movies")],
      "No access",
      "cider has no access to /movies, so it was not scanned.",
    ],
    [
      [skipped("no_access", "/movies"), skipped("no_access", "/tv")],
      "No access",
      "cider has no access to /movies and /tv, so they were not scanned.",
    ],
    [
      [skipped("no_access", "/movies"), skipped("not_found", "/tv")],
      "Folder not found",
      "/tv was not found, so it was not scanned. cider has no access to /movies, so it was not scanned.",
    ],
    [
      [skipped("not_found", "/movies", { done: 120, total: 1_340 })],
      "Folder not found",
      "/movies disappeared during the scan; 120 of 1,340 were scanned.",
    ],
    [
      [skipped("no_access", "/movies", { done: 1, total: 2 }), skipped("no_access", "/tv")],
      "No access",
      "cider has no access to /tv, so it was not scanned. cider lost access to /movies during the scan; 1 of 2 were scanned.",
    ],
  ])("reads a completed scan that passed over %j as %s, in red", (roots, chip, sentence) => {
    const ended = { state: "completed", roots };
    expect({ chip: word(scanChip(ended)), sentence: skippedFolders(ended) }).toEqual({
      chip: { tone: "failed", word: chip },
      sentence,
    });
  });

  it("keeps a running scan's own chip while it passes a folder over", () => {
    const running = { state: "running", roots: [skipped("not_found", "/movies")] };
    expect(word(scanChip(running))).toEqual({ tone: "downloading", word: "Running" });
    expect(skippedFolders(running)).toBeNull();
  });
});

describe("connectionChip", () => {
  const passed = { state: "probed", result: { ok: true, message: "Connection healthy." } } as const;
  const failed = { state: "probed", result: { ok: false, message: "Connection failed." } } as const;

  it.each([
    ["server", { state: "unset" }, { tone: "off", word: "Not connected" }],
    ["server", { state: "checking" }, { tone: "off", word: "Checking" }],
    ["server", passed, { tone: "available", word: "Connected" }],
    ["server", failed, { tone: "failed", word: "Can't connect" }],
    ["source", { state: "unset" }, { tone: "missing", word: "Not set up" }],
    ["source", { state: "checking" }, { tone: "off", word: "Checking" }],
    ["source", passed, { tone: "available", word: "Healthy" }],
    ["source", failed, { tone: "failed", word: "Failing" }],
  ] as const)("a %s %j reads %j", (kind, check, expected) => {
    expect(word(connectionChip(check, kind))).toEqual(expected);
  });
});

describe("the fixed chips", () => {
  it("names each with its tone", () => {
    const chips = [
      DISABLED,
      BLOCKLISTED,
      factChip("missing", "No indexer enabled"),
      CANT_EDIT,
      KEEPS_ITS_FILE,
      REFUSED,
    ];
    expect(chips.map(word)).toEqual([
      { tone: "off", word: "Disabled" },
      { tone: "failed", word: "Blocklisted" },
      { tone: "missing", word: "No indexer enabled" },
      { tone: "failed", word: "Can't edit" },
      { tone: "available", word: "Keeps its file" },
      { tone: "failed", word: "Refused" },
    ]);
  });
});

describe("requestLine", () => {
  const nowMs = Date.parse("2026-11-15T12:00:00");
  const daysAgo = (days: number) => new Date(nowMs - days * 86_400_000).toISOString();
  type Progress = NonNullable<AdminRequestView["progress"]>;
  const lineOf = (
    progress: Progress | null,
    { year = 2026, libraryId = 7 }: { year?: number; libraryId?: number | null } = {},
  ) => {
    const result = requestLine(
      {
        audience: "operator",
        request: { status: "approved", progress, year, library_id: libraryId },
      },
      nowMs,
    );
    return result === null ? null : { ...word(result.status), condition: result.condition };
  };

  it("reads each approved condition as one word on its tone", () => {
    expect([
      lineOf({ kind: "downloading", progress: 0.624 }),
      lineOf({ kind: "seasons", complete: 1, requested: 2 }),
      lineOf({ kind: "waiting_for_release", release: "digital", on: "2026-12-03T00:00:00Z" }),
      lineOf({ kind: "waiting_for_release", release: null, on: null }),
      lineOf({ kind: "waiting_for_release", release: null, on: null }, { year: 2029 }),
      lineOf({ kind: "waiting_to_air", on: "2027-01-08T00:00:00Z" }),
      lineOf({ kind: "waiting_to_air", on: null }),
    ]).toEqual([
      { tone: "downloading", word: "Downloading", condition: "downloading" },
      { tone: "downloading", word: "Partly downloaded", condition: "seasons" },
      { tone: "upcoming", word: "Waiting", condition: "waiting_for_release" },
      { tone: "upcoming", word: "Waiting", condition: "release_undated" },
      { tone: "off", word: "Not released", condition: "not_released" },
      { tone: "upcoming", word: "Waiting", condition: "waiting_to_air" },
      { tone: "upcoming", word: "Waiting", condition: "waiting_to_air" },
    ]);
  });

  it("reads a series with no requested season complete as still searching", () => {
    expect([
      lineOf({ kind: "seasons", complete: 0, requested: 3 }),
      lineOf({ kind: "seasons", complete: 1, requested: 3 }),
    ]).toEqual([
      { tone: "off", word: "Searching", condition: "searching" },
      { tone: "downloading", word: "Partly downloaded", condition: "seasons" },
    ]);
  });

  it("names no release kind a movie waits for", () => {
    const waits = (["cinema", "physical", "digital_and_physical"] as const).map(
      (release) =>
        lineOf({ kind: "waiting_for_release", release, on: "2026-12-03T00:00:00Z" })?.word,
    );
    expect(waits).toEqual(["Waiting", "Waiting", "Waiting"]);
  });

  it("keeps the day a completed request became available", () => {
    expect([
      lineOf({ kind: "available", since: "2026-11-02T10:00:00Z", seasons: null }),
      lineOf({ kind: "available", since: "2026-10-28T10:00:00Z", seasons: 2 }),
      lineOf({ kind: "available", since: "2026-10-21T10:00:00Z", seasons: 1 }),
    ]).toEqual([
      { tone: "available", word: "Available since 2 Nov", condition: "available" },
      { tone: "available", word: "Available since 28 Oct · 2 seasons", condition: "available" },
      { tone: "available", word: "Available since 21 Oct · 1 season", condition: "available" },
    ]);
  });

  it("reads a search by how it ended: searching, grabbed, nothing found or failed", () => {
    const searched = (outcome: SearchResultView | null, at: string | null = daysAgo(2)) =>
      lineOf({ kind: "searching", last_search_at: at, outcome });
    expect([
      searched({ reason: "no_results" }),
      searched({ reason: "all_refused", candidates: 4 }),
      searched({ reason: "search_error" }, daysAgo(1)),
      searched({ reason: "grabbed", candidates: 3, release_title: "Movie.2026.1080p" }),
      searched(null, null),
      searched(null),
    ]).toEqual([
      { tone: "missing", word: "Nothing found", condition: "search_failed" },
      { tone: "missing", word: "Nothing found", condition: "search_failed" },
      { tone: "failed", word: "Failed", condition: "search_failed" },
      { tone: "downloading", word: "Grabbed", condition: "searching" },
      { tone: "off", word: "Searching", condition: "searching" },
      { tone: "off", word: "Searching", condition: "searching" },
    ]);
  });

  it("reads a search no source could answer as not searched", () => {
    expect(
      lineOf({
        kind: "searching",
        last_search_at: daysAgo(2),
        outcome: { reason: "sources_unavailable", sources: ["The Pirate Bay"] },
      }),
    ).toEqual({ tone: "missing", word: "Not searched", condition: "search_failed" });
  });

  it.each<[SearchResultView, string, string]>([
    [
      { reason: "all_identity_rejected", candidates: 2, sample_titles: [] },
      "missing",
      "Nothing found",
    ],
    [{ reason: "unconfirmed", candidates: 1 }, "missing", "Nothing found"],
    [{ reason: "all_blocklisted", candidates: 1 }, "missing", "Nothing found"],
    [{ reason: "all_judged", candidates: 1 }, "missing", "Nothing found"],
    [{ reason: "no_capable_client", candidates: 1 }, "missing", "Nothing found"],
    [{ reason: "availability_blocked" }, "missing", "Nothing found"],
    [{ reason: "grab_error", candidates: 1, release_title: "M" }, "failed", "Failed"],
    [
      { reason: "unwanted_mid_search", candidates: 1, release_title: "M" },
      "missing",
      "Nothing found",
    ],
    [{ reason: "unreached" }, "missing", "Nothing found"],
  ])("reads a search that ended %o as one word", (outcome, tone, expected) => {
    expect(lineOf({ kind: "searching", last_search_at: null, outcome })).toEqual({
      tone,
      word: expected,
      condition: "search_failed",
    });
  });

  it("says a title left the library, and shows nothing for an unread line", () => {
    expect([lineOf(null, { libraryId: null }), lineOf(null)]).toEqual([
      { tone: "missing", word: "Not in library", condition: "not_in_library" },
      null,
    ]);
  });
});

describe("requestLine for the requester", () => {
  const nowMs = Date.parse("2026-11-15T12:00:00");
  type Subject = Extract<Parameters<typeof requestLine>[0], { audience: "requester" }>["request"];
  const lineOf = (request: Subject) => {
    const result = requestLine({ audience: "requester", request }, nowMs);
    return result === null ? null : { ...word(result.status), condition: result.condition };
  };

  it("says a completed request is in the library since it arrived", () => {
    expect([
      lineOf({
        status: "completed",
        progress: { kind: "available", since: "2026-11-02T10:00:00Z", seasons: null },
      }),
      lineOf({
        status: "completed",
        progress: { kind: "available", since: "2026-10-14T10:00:00Z", seasons: 2 },
      }),
    ]).toEqual([
      { tone: "available", word: "In library since 2 Nov", condition: "available" },
      { tone: "available", word: "In library since 14 Oct · 2 seasons", condition: "available" },
    ]);
  });

  it("tells the requester no source was available for the last search", () => {
    expect(
      lineOf({
        status: "approved",
        progress: {
          kind: "searching",
          last_search_at: new Date(nowMs - 2 * 3_600_000).toISOString(),
          outcome: "sources_unavailable",
        },
      }),
    ).toEqual({
      tone: "missing",
      word: "No source available, searched 2 h ago",
      condition: "search_failed",
    });
  });

  it("words the requester's progress in sentences", () => {
    expect([
      lineOf({ status: "approved", progress: { kind: "downloading", progress: 0.62 } }),
      lineOf({
        status: "approved",
        year: 2026,
        progress: { kind: "waiting_for_release", release: "digital", on: "2026-12-03T00:00:00Z" },
      }),
      lineOf({
        status: "approved",
        year: 2026,
        progress: { kind: "waiting_for_release", release: null, on: null },
      }),
      lineOf({
        status: "approved",
        progress: {
          kind: "searching",
          last_search_at: new Date(nowMs - 2 * 86_400_000).toISOString(),
          outcome: "no_results",
        },
      }),
    ]).toEqual([
      { tone: "downloading", word: "Downloading, 62%", condition: "downloading" },
      {
        tone: "upcoming",
        word: "Waiting for digital release on 3 Dec",
        condition: "waiting_for_release",
      },
      { tone: "upcoming", word: "Waiting for release, no date yet", condition: "release_undated" },
      { tone: "missing", word: "Nothing found, searched 2 days ago", condition: "search_failed" },
    ]);
  });

  it("keeps the season count of a series with no requested season complete", () => {
    expect(
      lineOf({ status: "approved", progress: { kind: "seasons", complete: 0, requested: 3 } }),
    ).toEqual({ tone: "off", word: "0 of 3 seasons complete", condition: "searching" });
  });

  it("keeps a sentence for every kind of progress", () => {
    const approved = (progress: NonNullable<Subject["progress"]>, year = 2026) =>
      lineOf({ status: "approved", year, progress })?.word;
    const twoDaysAgo = new Date(nowMs - 2 * 86_400_000).toISOString();
    expect([
      approved({ kind: "seasons", complete: 1, requested: 2 }),
      approved({ kind: "seasons", complete: 0, requested: 1 }),
      approved({ kind: "waiting_for_release", release: "cinema", on: "2026-12-03T00:00:00Z" }),
      approved({ kind: "waiting_for_release", release: "physical", on: "2026-12-03T00:00:00Z" }),
      approved({
        kind: "waiting_for_release",
        release: "digital_and_physical",
        on: "2026-12-03T00:00:00Z",
      }),
      approved({ kind: "waiting_for_release", release: null, on: null }, 2029),
      approved({ kind: "waiting_to_air", on: "2027-01-08T00:00:00Z" }),
      approved({ kind: "waiting_to_air", on: null }),
      approved({ kind: "searching", last_search_at: twoDaysAgo, outcome: "grabbed" }),
      approved({ kind: "searching", last_search_at: twoDaysAgo, outcome: "search_error" }),
      approved({ kind: "searching", last_search_at: twoDaysAgo, outcome: null }),
      approved({ kind: "searching", last_search_at: null, outcome: null }),
    ]).toEqual([
      "1 of 2 seasons complete",
      "0 of 1 season complete",
      "Waiting for cinema release on 3 Dec",
      "Waiting for physical release on 3 Dec",
      "Waiting for digital and physical release on 3 Dec",
      "Not released, expected 2029",
      "Waiting to air on 8 Jan",
      "Waiting to air, no date yet",
      "Grabbed 2 days ago",
      "Search failed, searched 2 days ago",
      "Searched 2 days ago",
      "Not searched yet",
    ]);
  });

  it("reads a pending, a declined and an approved request with no progress", () => {
    expect([
      lineOf({ status: "pending", progress: null }),
      lineOf({ status: "declined", progress: null }),
      lineOf({ status: "approved", progress: null }),
    ]).toEqual([
      { tone: "upcoming", word: "Waiting for approval", condition: "pending" },
      { tone: "failed", word: "Declined", condition: "declined" },
      { tone: "upcoming", word: "Approved", condition: "approved" },
    ]);
  });
});
