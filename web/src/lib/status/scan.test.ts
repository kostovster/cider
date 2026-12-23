import { describe, expect, it } from "vitest";

import type { ScanRootView } from "@/lib/api";
import { REFUSED, scanChip, skippedFolders } from "@/lib/status/scan";
import { word } from "@/test/status";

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

describe("the fixed chip of a review candidate", () => {
  it("says that its Adopt was refused, on the failed tone", () => {
    expect(word(REFUSED)).toEqual({ tone: "failed", word: "Refused" });
  });
});
