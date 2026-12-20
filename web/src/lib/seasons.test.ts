import { describe, expect, it } from "vitest";

import { seasonName, seasonsName } from "@/lib/seasons";

describe("seasonName", () => {
  it("names season 0 Specials and every other season by its number", () => {
    expect(seasonName(0)).toBe("Specials");
    expect(seasonName(1)).toBe("Season 1");
    expect(seasonName(12)).toBe("Season 12");
  });
});

describe("seasonsName", () => {
  it("names one season, then a list ending in and", () => {
    expect(seasonsName([3])).toBe("Season 3");
    expect(seasonsName([1, 2])).toBe("Seasons 1 and 2");
    expect(seasonsName([1, 2, 3])).toBe("Seasons 1, 2 and 3");
  });

  it("names the specials last, never as season 0", () => {
    expect(seasonsName([0])).toBe("Specials");
    expect(seasonsName([0, 1])).toBe("Season 1 and Specials");
    expect(seasonsName([0, 1, 2])).toBe("Seasons 1, 2 and Specials");
  });
});
