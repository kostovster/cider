import { describe, expect, it } from "vitest";

import { arrivedLine, arrivedTotal, narrowed } from "@/lib/arrived";
import { makeArrived, makeArrivedMockup } from "@/test/fixtures";

const NOW = new Date(2026, 10, 11, 10, 0);
const WEEK = makeArrivedMockup(NOW);

describe("arrivedLine", () => {
  it("counts the movies, the episodes of every series and the albums", () => {
    expect(arrivedLine(WEEK)).toBe("2 movies · 11 episodes · 30 albums");
  });

  it("says one of a kind in the singular and leaves out a kind of which nothing came", () => {
    expect(arrivedLine(makeArrived({ movies: WEEK.movies.slice(0, 1) }))).toBe("1 movie");
    expect(arrivedLine(makeArrived({ series: WEEK.series.slice(1, 2) }))).toBe("1 episode");
    expect(arrivedLine(makeArrived({ albums: 1 }))).toBe("1 album");
    expect(arrivedLine(makeArrived())).toBe("");
  });
});

describe("arrivedTotal", () => {
  it("adds up every kind", () => {
    expect([arrivedTotal(WEEK), arrivedTotal(makeArrived())]).toEqual([43, 0]);
  });
});

describe("narrowed", () => {
  it("keeps what the chip names", () => {
    const line = (lens: Parameters<typeof narrowed>[1]) => arrivedLine(narrowed(WEEK, lens));
    expect([line("all"), line("movies"), line("episodes"), line("albums")]).toEqual([
      "2 movies · 11 episodes · 30 albums",
      "2 movies",
      "11 episodes",
      "30 albums",
    ]);
  });
});
