import { describe, expect, it } from "vitest";

import type { MovieView } from "@/lib/api";
import { makeAcquisitionStatus, makeMovie } from "@/test/fixtures";
import { movieSentence } from "@/routes/admin/movie/movie-state";

describe("an available movie", () => {
  it.each([
    ["BluRay1080p", "Available in Blu-ray 1080p"],
    ["Unknown", "Available"],
    [null, "Available"],
  ])("with a file of quality %j reads %j", (quality, sentence) => {
    const state = movieSentence({
      movie: makeMovie({ state: "available", quality }),
      acquisition: makeAcquisitionStatus(),
      progress: undefined,
    });
    expect(state).toEqual({ sentence, detail: null });
  });

  it.each([
    [true, "Best quality reached"],
    [false, "Not monitored"],
  ])("unmonitored, with best_quality_reached %j, says %j", (best_quality_reached, detail) => {
    const state = movieSentence({
      movie: makeMovie({
        state: "available",
        quality: "WebDl2160p",
        monitored: false,
        best_quality_reached,
      }),
      acquisition: makeAcquisitionStatus(),
      progress: undefined,
    });
    expect(state).toEqual({ sentence: "Available in WEB-DL 2160p", detail });
  });
});

describe("an available movie below its cutoff", () => {
  const nowMs = new Date(2026, 10, 16, 11, 0).getTime();
  const sought = makeMovie({
    state: "available",
    quality: "BluRay1080p",
    seeks_better_copy: true,
    last_search_at: new Date(2026, 10, 16, 6, 0).toISOString(),
    next_search_at: new Date(2026, 10, 17, 6, 0).toISOString(),
    search_tier: "daily",
  });

  it("says cider is looking for a better copy and when it searches next", () => {
    const state = movieSentence({
      movie: sought,
      acquisition: makeAcquisitionStatus({ verdict: "upgrading" }),
      progress: undefined,
      nowMs,
    });
    expect(state).toEqual({
      sentence: "Available in Blu-ray 1080p",
      detail: "Looking for a better copy · next search tomorrow 06:00",
    });
  });

  it("says a better copy is downloading while one does", () => {
    const state = movieSentence({
      movie: { ...sought, next_search_at: null, search_tier: null },
      acquisition: makeAcquisitionStatus({
        verdict: "waiting",
        gates: [{ kind: "downloading" }],
      }),
      progress: 0.45,
      nowMs,
    });
    expect(state).toEqual({
      sentence: "Available in Blu-ray 1080p",
      detail: "Downloading a better copy 45%",
    });
  });

  it("reads available alone at its cutoff", () => {
    const state = movieSentence({
      movie: { ...sought, seeks_better_copy: false, next_search_at: null, search_tier: null },
      acquisition: makeAcquisitionStatus({ verdict: "complete" }),
      progress: undefined,
      nowMs,
    });
    expect(state).toEqual({ sentence: "Available in Blu-ray 1080p", detail: null });
  });
});

describe("a movie only in cinemas", () => {
  const nowMs = new Date(2026, 11, 22, 8, 30).getTime();
  const inCinemas = makeMovie({
    state: "missing",
    only_in_cinemas_since: new Date(2026, 11, 18, 12).toISOString(),
    last_search_at: new Date(2026, 11, 22, 5, 5).toISOString(),
    last_outcome: {
      since: new Date(2026, 11, 22, 5, 5).toISOString(),
      season_pack: false,
      result: { reason: "no_results" },
    },
    next_search_at: new Date(2026, 11, 22, 9, 5).toISOString(),
    search_tier: "regular",
  });
  const sentenceOf = (movie: MovieView, acquisition = makeAcquisitionStatus()) =>
    movieSentence({ movie, acquisition, progress: undefined, nowMs });

  it("says since when, over when it was searched and is searched next", () => {
    expect(sentenceOf(inCinemas)).toEqual({
      sentence: "In cinemas since 18 Dec",
      detail: "Searched today at 05:05 · next search 09:05",
    });
  });

  it("says when it is searched first", () => {
    expect(sentenceOf({ ...inCinemas, last_search_at: null, last_outcome: null })).toEqual({
      sentence: "In cinemas since 18 Dec",
      detail: "Next search 09:05",
    });
  });

  it("says it is not monitored in place of its searches", () => {
    expect(sentenceOf({ ...inCinemas, monitored: false })).toEqual({
      sentence: "In cinemas since 18 Dec",
      detail: "Not monitored",
    });
  });

  it("leads with a grab that failed", () => {
    const held = makeAcquisitionStatus({
      gates: [
        {
          kind: "failure_backoff",
          consecutive_failures: 2,
          last_failed_at: new Date(2026, 11, 22, 6, 0).toISOString(),
          until: new Date(2026, 11, 22, 14, 0).toISOString(),
        },
      ],
    });
    expect(sentenceOf(inCinemas, held)).toEqual({
      sentence: "Its grab failed twice in a row",
      detail: "Next try 14:00",
    });
  });
});

describe("a missing movie that held a file", () => {
  const nowMs = new Date(2026, 11, 22, 11, 0).getTime();
  // What its delete leaves: the loop's last search, and no word on how it ended.
  const lost = makeMovie({
    state: "missing",
    last_search_at: new Date(2026, 11, 18, 10, 12).toISOString(),
    last_outcome: null,
    next_search_at: new Date(2026, 11, 22, 14, 12).toISOString(),
    search_tier: "regular",
  });
  const sentenceOf = (movie: MovieView, lostFile = true) =>
    movieSentence({
      movie,
      acquisition: makeAcquisitionStatus(),
      progress: undefined,
      lostFile,
      nowMs,
    });

  it("is looked for until a search of it has ended", () => {
    expect(sentenceOf(lost)).toEqual({
      sentence: "Looking for another copy",
      detail: "Searched on 18 Dec · next search 14:12",
    });
    expect(sentenceOf({ ...lost, last_search_at: null })).toEqual({
      sentence: "Looking for another copy",
      detail: "Next search 14:12",
    });
  });

  it("says how that search ended, though the loop last searched before the delete", () => {
    const ended: MovieView = {
      ...lost,
      last_outcome: {
        since: new Date(2026, 11, 22, 10, 59).toISOString(),
        season_pack: false,
        result: { reason: "no_results" },
      },
    };
    expect(sentenceOf(ended)).toEqual({
      sentence: "Nothing found",
      detail: "Searched today at 10:59 · next search 14:12",
    });
  });

  it("says no such thing of a movie that never held one, or is not monitored", () => {
    expect(sentenceOf({ ...lost, last_search_at: null }, false).sentence).toBe("Not searched yet");
    expect(sentenceOf({ ...lost, monitored: false })).toEqual({
      sentence: "No file",
      detail: "Not monitored",
    });
  });
});

describe("a next search whose time has passed", () => {
  const nowMs = new Date(2026, 11, 22, 19, 1).getTime();
  const passed = new Date(2026, 11, 18, 15, 0).toISOString();
  const detailOf = (movie: MovieView) =>
    movieSentence({ movie, acquisition: makeAcquisitionStatus(), progress: undefined, nowMs })
      .detail;

  it("comes soon, never on a day gone by", () => {
    const missing = makeMovie({
      state: "missing",
      last_search_at: null,
      last_outcome: null,
      next_search_at: passed,
      search_tier: "regular",
    });
    expect(detailOf(missing)).toBe("Next search soon");
    expect(
      detailOf({ ...missing, last_search_at: new Date(2026, 11, 22, 19, 0).toISOString() }),
    ).toBe("Searched today at 19:00 · next search soon");
  });

  it("comes soon for a better copy too", () => {
    const held = makeMovie({
      state: "available",
      quality: "WebDl1080p",
      seeks_better_copy: true,
      next_search_at: passed,
      search_tier: "daily",
    });
    expect(detailOf(held)).toBe("Looking for a better copy · next search soon");
  });
});

describe("a next try on the following day", () => {
  it("does not read as a time later today", () => {
    // Four failures in a row back the movie off 32 h: failed 08:00 today, next try 16:00 tomorrow.
    const nowMs = new Date(2026, 10, 16, 9, 0).getTime();
    const acquisition = makeAcquisitionStatus({
      gates: [
        {
          kind: "failure_backoff",
          consecutive_failures: 4,
          last_failed_at: new Date(2026, 10, 16, 8, 0).toISOString(),
          until: new Date(2026, 10, 17, 16, 0).toISOString(),
        },
      ],
    });
    const state = movieSentence({
      movie: makeMovie({ state: "missing", monitored: true }),
      acquisition,
      progress: undefined,
      nowMs,
    });
    expect(state).toEqual({
      sentence: "Its grab failed 4 times in a row",
      detail: "Next try tomorrow 16:00",
    });
  });
});

describe("the page's last search", () => {
  const nowMs = new Date(2026, 10, 16, 11, 0).getTime();
  const outcome = (since: Date) => ({
    since: since.toISOString(),
    season_pack: false,
    result: { reason: "no_results" as const },
  });

  it("dates an outcome newer than the loop's last search by the outcome", () => {
    const state = movieSentence({
      movie: makeMovie({
        state: "missing",
        last_search_at: new Date(2026, 10, 13, 10, 12).toISOString(),
        last_outcome: outcome(new Date(2026, 10, 16, 10, 0)),
        next_search_at: null,
      }),
      acquisition: makeAcquisitionStatus(),
      progress: undefined,
      nowMs,
    });
    expect(state).toEqual({ sentence: "Nothing found", detail: "Searched today at 10:00" });
  });

  it("dates a movie searched only by hand", () => {
    const state = movieSentence({
      movie: makeMovie({
        state: "missing",
        last_search_at: null,
        last_outcome: outcome(new Date(2026, 10, 12, 9, 30)),
        next_search_at: null,
      }),
      acquisition: makeAcquisitionStatus(),
      progress: undefined,
      nowMs,
    });
    expect(state).toEqual({ sentence: "Nothing found", detail: "Searched on 12 Nov" });
  });

  it("names the sources the last search missed", () => {
    const state = movieSentence({
      movie: makeMovie({
        state: "missing",
        last_search_at: null,
        last_outcome: {
          ...outcome(new Date(2026, 10, 12, 9, 30)),
          result: { reason: "no_results", missed_sources: ["The Pirate Bay"] },
        },
        next_search_at: null,
      }),
      acquisition: makeAcquisitionStatus(),
      progress: undefined,
      nowMs,
    });
    expect(state).toEqual({
      sentence: "Nothing found; The Pirate Bay sat out this search",
      detail: "Searched on 12 Nov",
    });
  });
});
