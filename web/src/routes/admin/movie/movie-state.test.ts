import { describe, expect, it } from "vitest";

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
