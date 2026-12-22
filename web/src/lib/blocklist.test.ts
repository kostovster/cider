import { describe, expect, it } from "vitest";

import type { BlocklistEntryView } from "@/lib/api";
import { blockedNames, expiryDays, expiryLine, expires, reasonLabel } from "@/lib/blocklist";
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
    ...overrides,
  };
}

describe("reasonLabel", () => {
  it("says each reason cider writes in plain words", () => {
    const reasons = [
      "no file transferred: 12 still waiting in the peer's queue",
      "7 of 18 files did not transfer: 7 rejected by the peer",
      "a file in the album batch failed to transfer",
      "stalled: no download progress within the stall TTL",
      "grab refused twice: the soulseek peer did not answer the folder listing",
      "download client reported an error: unregistered torrent",
      "download vanished from the client before completing",
      "completed download matched no wanted episode in the library",
      "completed download matched no track of its album",
      "completed download holds no audio file in a format cider imports",
      "completed download holds no video file cider imports",
      "completed download's movie file is too small for the movie's runtime",
      "deleted by operator",
    ];
    expect(reasons.map(reasonLabel)).toEqual([
      "Soulseek batch failed to transfer",
      "Soulseek batch failed to transfer",
      "A file failed to transfer",
      "Stalled, no progress",
      "Refused twice when grabbed",
      "The download client reported an error",
      "Vanished from the download client",
      "Matched no wanted episode",
      "Matched no track of its album",
      "Held no audio file cider imports",
      "Held no video file cider imports",
      "Movie file too small for its runtime",
      "Deleted by you",
    ]);
  });

  it("shows a reason no writer is known to write as written", () => {
    expect(reasonLabel("a reason no writer is known to write")).toBe(
      "A reason no writer is known to write",
    );
  });
});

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

describe("the filters", () => {
  it("count only temporary entries as expiring", () => {
    expect(
      (["temporary", "matcher", "permanent"] as const).map((kind) => expires(entry({ kind }))),
    ).toEqual([true, false, false]);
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
