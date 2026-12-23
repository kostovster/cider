import type {
  AdminRequestView,
  HardlinkStateView,
  RootFolderView,
  SearchResultView,
} from "@/lib/api";
import { requestLine } from "@/lib/status";
import {
  clientChip,
  connectionChip,
  DISABLED,
  hardlinkChip,
  healthChip,
  probeChip,
  rootFolderChip,
  sitOutChip,
} from "@/lib/status/connections";
import { EMPTY_ROOT_FOLDER, makeEpisodesReady } from "@/test/fixtures";
import { word } from "@/test/status";
import { describe, expect, it } from "vitest";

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

describe("clientChip", () => {
  const answering = { enabled: true, health: "healthy", unread_since: null } as const;
  it.each([
    ["one that answers", {}, { tone: "available", word: "Healthy" }],
    [
      "one with a fault a Test found",
      { health: "unhealthy" },
      { tone: "failed", word: "Unhealthy" },
    ],
    [
      "one whose queue cider cannot read",
      { health: "unhealthy", unread_since: 1_762_300_000 },
      { tone: "failed", word: "Not answering" },
    ],
    ["one not read yet", { health: null }, { tone: "off", word: "Checking" }],
    [
      "one switched off while silent",
      { enabled: false, health: "unhealthy", unread_since: 1_762_300_000 },
      { tone: "off", word: "Disabled" },
    ],
  ] as const)("reads %s", (_case, client, expected) => {
    expect(word(clientChip({ ...answering, ...client }))).toEqual(expected);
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
      { ok: false, cause: "slowed", message: "Slowed down by the site." },
      { tone: "missing", word: "Slowed down by the site." },
    ],
    [
      { ok: false, cause: "home-network", message: "Connection failed." },
      { tone: "failed", word: "Connection failed." },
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

describe("the fixed chip of a resource", () => {
  it("says that the operator switched it off, on the off tone", () => {
    expect(word(DISABLED)).toEqual({ tone: "off", word: "Disabled" });
  });
});

describe("requestLine", () => {
  const nowMs = Date.parse("2026-11-15T12:00:00");
  const daysAgo = (days: number) => new Date(nowMs - days * 86_400_000).toISOString();
  type Progress = NonNullable<AdminRequestView["progress"]>;
  const DECIDED_AT = Date.parse("2026-10-28T10:00:00") / 1000;
  const fullLineOf = (
    progress: Progress | null,
    {
      year = 2026,
      libraryId = 7,
      status = "approved",
    }: { year?: number; libraryId?: number | null; status?: AdminRequestView["status"] } = {},
  ) =>
    requestLine(
      {
        audience: "operator",
        request: { status, progress, year, library_id: libraryId, decided_at: DECIDED_AT },
      },
      nowMs,
    );
  const lineOf = (...args: Parameters<typeof fullLineOf>) => {
    const result = fullLineOf(...args);
    return result === null ? null : { ...word(result.status), condition: result.condition };
  };
  const episodes = (
    [ready, aired]: readonly [number, number],
    { next = null, download = null }: { next?: string | null; download?: number | null } = {},
  ): Progress => ({
    kind: "episodes",
    ...makeEpisodesReady(ready, aired, next),
    download_progress: download,
    complete_seasons: 2,
  });

  it("reads each approved condition as one word on its tone", () => {
    expect([
      lineOf({ kind: "downloading", progress: 0.624 }),
      lineOf({ kind: "waiting_for_release", release: "digital", on: "2026-12-03T00:00:00Z" }),
      lineOf({ kind: "waiting_for_release", release: null, on: null }),
      lineOf({ kind: "waiting_for_release", release: null, on: null }, { year: 2029 }),
      lineOf({ kind: "waiting_to_air", on: "2027-01-08T00:00:00Z" }),
      lineOf({ kind: "waiting_to_air", on: null }),
      lineOf({ kind: "in_cinemas", since: "2026-11-06T00:00:00Z" }),
    ]).toEqual([
      { tone: "downloading", word: "Downloading", condition: "downloading" },
      { tone: "upcoming", word: "Waiting", condition: "waiting_for_release" },
      { tone: "upcoming", word: "Waiting", condition: "release_undated" },
      { tone: "off", word: "Not released", condition: "not_released" },
      { tone: "upcoming", word: "Waiting", condition: "waiting_to_air" },
      { tone: "upcoming", word: "Waiting", condition: "waiting_to_air" },
      { tone: "upcoming", word: "In cinemas", condition: "in_cinemas" },
    ]);
  });

  it("reads an approved series by what is ready, its download ahead of it", () => {
    expect([
      lineOf(episodes([0, 9])),
      lineOf(episodes([8, 9])),
      lineOf(episodes([8, 9], { download: 0.62 })),
      lineOf(episodes([9, 9])),
    ]).toEqual([
      { tone: "off", word: "Searching", condition: "searching" },
      { tone: "missing", word: "Partly downloaded", condition: "partly_ready" },
      { tone: "downloading", word: "Downloading", condition: "downloading" },
      { tone: "available", word: "Available", condition: "available" },
    ]);
  });

  it("gives a bar only to a line that reports a download", () => {
    expect(
      [
        fullLineOf({ kind: "downloading", progress: 0.4 }),
        fullLineOf(episodes([8, 9], { download: 0.62 })),
        fullLineOf(episodes([8, 9])),
        fullLineOf(episodes([8, 9], { download: 0.62 }), { status: "completed" }),
      ].map((result) => result?.download),
    ).toEqual([0.4, 0.62, null, null]);
  });

  it("reads a completed series by what it holds, or what it still waits for", () => {
    const completed = (progress: Progress) => lineOf(progress, { status: "completed" });
    expect([
      completed(episodes([9, 9])),
      completed(episodes([1, 7])),
      completed(episodes([0, 7], { next: "2026-12-24T00:00:00Z" })),
      completed(episodes([0, 7])),
      completed({ kind: "gone" }),
    ]).toEqual([
      { tone: "available", word: "Available since 28 Oct · 2 seasons", condition: "available" },
      { tone: "available", word: "1 of 7 episodes ready", condition: "partly_ready" },
      { tone: "upcoming", word: "Waiting", condition: "waiting_to_air" },
      { tone: "off", word: "Searching", condition: "searching" },
      { tone: "off", word: "No longer in the library", condition: "gone" },
    ]);
  });

  it("names no release kind a movie waits for", () => {
    const waits = (["cinema", "physical", "digital_and_physical"] as const).map(
      (release) =>
        lineOf({ kind: "waiting_for_release", release, on: "2026-12-03T00:00:00Z" })?.word,
    );
    expect(waits).toEqual(["Waiting", "Waiting", "Waiting"]);
  });

  it("keeps the day a completed movie request became available", () => {
    expect(lineOf({ kind: "available", since: "2026-11-02T10:00:00Z" })).toEqual({
      tone: "available",
      word: "Available since 2 Nov",
      condition: "available",
    });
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

  it("says a completed movie request is in the library since it arrived", () => {
    expect(
      lineOf({
        status: "completed",
        progress: { kind: "available", since: "2026-11-02T10:00:00Z" },
      }),
    ).toEqual({ tone: "available", word: "In library since 2 Nov", condition: "available" });
  });

  it("says a completed request's title is gone, and nothing while its line cannot be read", () => {
    expect([
      lineOf({ status: "completed", progress: { kind: "gone" } }),
      lineOf({ status: "completed", progress: null }),
    ]).toEqual([{ tone: "off", word: "No longer in the library", condition: "gone" }, null]);
  });

  it.each<{
    name: string;
    status: "approved" | "completed";
    ready: readonly [number, number];
    next?: string;
    download?: number;
    expected: { tone: string; word: string; detail: string | null; download: number | null };
  }>([
    {
      name: "leads with what is ready, then the next one",
      status: "approved",
      ready: [8, 9],
      next: "2026-12-25T00:00:00Z",
      expected: {
        tone: "available",
        word: "8 of 9 episodes ready",
        detail: "Next one Fri 25 Dec",
        download: null,
      },
    },
    {
      name: "puts a download under what is ready",
      status: "approved",
      ready: [8, 9],
      next: "2026-12-25T00:00:00Z",
      download: 0.62,
      expected: {
        tone: "available",
        word: "8 of 9 episodes ready",
        detail: "Downloading, 62%",
        download: 0.62,
      },
    },
    {
      name: "looks for a series with nothing ready",
      status: "approved",
      ready: [0, 9],
      next: "2026-12-25T00:00:00Z",
      expected: {
        tone: "off",
        word: "Looking for it",
        detail: "Next one Fri 25 Dec",
        download: null,
      },
    },
    {
      name: "counts a finished series the same way",
      status: "completed",
      ready: [9, 9],
      expected: { tone: "available", word: "9 episodes ready", detail: null, download: null },
    },
    {
      name: "waits for the next one of a finished series with nothing ready",
      status: "completed",
      ready: [0, 7],
      next: "2026-12-24T00:00:00Z",
      expected: { tone: "upcoming", word: "Next one Thu 24 Dec", detail: null, download: null },
    },
    {
      name: "looks for the undated season of a finished series with nothing ready",
      status: "completed",
      ready: [0, 7],
      expected: { tone: "off", word: "Looking for it", detail: null, download: null },
    },
  ])("$name", ({ status, ready, next = null, download = null, expected }) => {
    const result = requestLine(
      {
        audience: "requester",
        request: {
          status,
          progress: {
            kind: "episodes",
            ...makeEpisodesReady(ready[0], ready[1], next),
            download_progress: download,
          },
        },
      },
      nowMs,
    );
    expect({
      ...word(result?.status ?? null),
      detail: result?.detail,
      download: result?.download,
    }).toEqual(expected);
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

  it("keeps a sentence for every kind of progress", () => {
    const approved = (progress: NonNullable<Subject["progress"]>, year = 2026) =>
      lineOf({ status: "approved", year, progress })?.word;
    const twoDaysAgo = new Date(nowMs - 2 * 86_400_000).toISOString();
    expect([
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
      approved({ kind: "in_cinemas", since: "2026-11-06T00:00:00Z" }),
      approved({ kind: "searching", last_search_at: twoDaysAgo, outcome: "grabbed" }),
      approved({ kind: "searching", last_search_at: twoDaysAgo, outcome: "search_error" }),
      approved({ kind: "searching", last_search_at: twoDaysAgo, outcome: null }),
      approved({ kind: "searching", last_search_at: null, outcome: null }),
    ]).toEqual([
      "Waiting for cinema release on 3 Dec",
      "Waiting for physical release on 3 Dec",
      "Waiting for digital and physical release on 3 Dec",
      "Not released, expected 2029",
      "Starts Fri 8 Jan",
      "Waiting to air, no date yet",
      "In cinemas since 6 Nov",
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
