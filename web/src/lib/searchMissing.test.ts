import { describe, expect, it } from "vitest";

import { searchMissingFailed, searchMissingMessage } from "@/lib/searchMissing";
import { makeSearchMissingView as tally } from "@/test/fixtures";

describe("searchMissingMessage", () => {
  it("leads with the grab for each kind", () => {
    expect(searchMissingMessage("movie", tally({ grabbed: 1 }))).toBe("Grabbed a release");
    expect(searchMissingMessage("series", tally({ considered: 3, grabbed: 2 }))).toBe(
      "Grabbed 2 missing episodes",
    );
    expect(searchMissingMessage("artist", tally({ considered: 1, grabbed: 1 }))).toBe(
      "Grabbed 1 missing album",
    );
  });

  it("says when there was nothing missing to grab", () => {
    expect(searchMissingMessage("series", tally({ considered: 0 }))).toBe(
      "Nothing missing to grab",
    );
    expect(searchMissingMessage("artist", tally({ considered: 0 }))).toBe(
      "Nothing missing to grab",
    );
  });
});

describe("searchMissingMessage, a search that grabbed nothing", () => {
  it("words each sentence without a dash", () => {
    expect(searchMissingMessage("movie", tally({ considered: 0 }))).toBe(
      "Nothing to grab: already have it, or not monitored",
    );
    expect(searchMissingMessage("movie", tally({}))).toBe("Searched and found no release");
    expect(searchMissingMessage("series", tally({ considered: 2, unreached: 1 }))).toBe(
      "Searched 2 missing episodes and found no release, 1 more search left for the background search",
    );
    expect(searchMissingMessage("artist", tally({ considered: 1 }))).toBe(
      "Searched 1 missing album and found no release",
    );
  });
});

describe("searchMissingFailed", () => {
  it("fails a movie run on any error, a series or artist run only when nothing was grabbed", () => {
    expect(searchMissingFailed("movie", tally({ errored: 1 }))).toBe(true);
    expect(searchMissingFailed("series", tally({ errored: 1, grabbed: 1 }))).toBe(false);
    expect(searchMissingFailed("artist", tally({ errored: 1 }))).toBe(true);
    expect(searchMissingFailed("series", tally({}))).toBe(false);
  });

  it("never fails a series or artist run that ran out of time with searches left for the background search", () => {
    expect(searchMissingFailed("series", tally({ errored: 1, unreached: 12 }))).toBe(false);
    expect(searchMissingFailed("artist", tally({ errored: 1, unreached: 3 }))).toBe(false);
  });
});

describe("searchMissingMessage, a run that ran out of time", () => {
  it("says so, with what it left for the background search", () => {
    expect(searchMissingMessage("series", tally({ errored: 1, unreached: 12 }))).toBe(
      "The search ran out of time, 12 more searches left for the background search",
    );
    expect(searchMissingMessage("series", tally({ errored: 1, unreached: 1 }))).toBe(
      "The search ran out of time, 1 more search left for the background search",
    );
    expect(searchMissingMessage("artist", tally({ errored: 1, unreached: 3 }))).toBe(
      "The search ran out of time, 3 left for the background search",
    );
  });
});
