import { describe, expect, it } from "vitest";

import type { BlocklistEntryView } from "@/lib/api";
import { blockedNames, expiryDays, expiryLine, expires, targetName } from "@/lib/blocklist";
import { nameQuery } from "@/lib/names";
import { makeBlocklistMockup } from "@/test/settings";

const NOW = new Date(2026, 10, 11, 12, 0);
const NOW_SECS = Math.floor(NOW.getTime() / 1000);
const DAY = 86_400;

function entry(overrides: Partial<BlocklistEntryView>): BlocklistEntryView {
  return {
    id: 1,
    release_id: "r1",
    reason: "deleted by operator",
    blocklisted_at: NOW_SECS,
    kind: "permanent",
    target_artist: null,
    ...overrides,
  };
}

describe("the rules and lines", () => {
  it("read how long an entry lasts off the expiring entries", () => {
    expect([expiryDays(makeBlocklistMockup(NOW)), expiryDays([entry({})])]).toEqual([14, null]);
  });

  it("count the days left, and say when an entry is due", () => {
    const at = (days: number) => entry({ kind: "temporary", expires_at: NOW_SECS + days * DAY });
    expect(
      [at(13), at(1), at(0.2), at(-1), entry({})].map((e) => expiryLine(e, NOW.getTime())),
    ).toEqual([
      "Expires in 13 days",
      "Expires within a day",
      "Expires within a day",
      "Expires now",
      null,
    ]);
  });
});

describe("targetName", () => {
  it("leads an album with its artist", () => {
    expect(
      [
        entry({ target_title: "MORE", target_artist: "K/DA" }),
        entry({ target_title: "Dune" }),
        entry({}),
      ].map(targetName),
    ).toEqual(["K/DA · MORE", "Dune", null]);
  });
});

describe("the filters", () => {
  it("count only temporary entries as expiring", () => {
    expect(
      (["temporary", "matcher", "permanent"] as const).map((kind) => expires(entry({ kind }))),
    ).toEqual([true, false, false]);
  });

  it("search an album by its artist, its title and both", () => {
    const blocked = entry({ title: "[EP] 2020", target_title: "MORE", target_artist: "K/DA" });
    expect(
      ["k/da", "more", "KDA more", "k/da more", "jazz"].map(
        (typed) => nameQuery(typed)?.match(blockedNames(blocked)) != null,
      ),
    ).toEqual([true, true, false, true, false]);
  });

  it("search the target and the release, whatever their dots and accents", () => {
    const blocked = entry({ title: "Amelie.2001.1080P", target_title: "Le Fabuleux Destin" });
    expect(
      ["amélie 2001", "fabuleux", "destin 1080p", "corner"].map(
        (typed) => nameQuery(typed)?.match(blockedNames(blocked)) != null,
      ),
    ).toEqual([true, true, true, false]);
  });
});
