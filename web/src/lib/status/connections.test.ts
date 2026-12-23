import { describe, expect, it } from "vitest";

import type { HardlinkStateView, RootFolderView } from "@/lib/api";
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
import { EMPTY_ROOT_FOLDER } from "@/test/fixtures";
import { word } from "@/test/status";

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
