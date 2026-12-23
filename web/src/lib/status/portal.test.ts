import { describe, expect, it } from "vitest";

import type { MovieCardView } from "@/lib/requestApi";
import {
  closedSeriesChip,
  episodesReadyChip,
  inCinemasChip,
  nextEpisodeText,
  nextReleaseText,
  portalChip,
  portalSeasonChip,
} from "@/lib/status/portal";
import { makeEpisodesReady } from "@/test/fixtures";
import { word } from "@/test/status";

describe("a movie's portal page", () => {
  const nowMs = Date.parse("2026-12-22T12:00:00Z");

  it("says since when the movie is out in cinemas alone, on the upcoming tone", () => {
    expect(word(inCinemasChip("2026-12-18T00:00:00Z", nowMs))).toEqual({
      tone: "upcoming",
      word: "In cinemas since 18 Dec",
    });
  });

  it("names the next release and its day, or that none is known", () => {
    expect([
      nextReleaseText({ release: "digital", on: "2027-01-19T00:00:00Z" }, nowMs),
      nextReleaseText({ release: "cinema", on: "2027-06-30T00:00:00Z" }, nowMs),
      nextReleaseText({ release: "digital_and_physical", on: "2027-02-02T00:00:00Z" }, nowMs),
      nextReleaseText({ release: null, on: null }, nowMs),
      nextReleaseText(null, nowMs),
    ]).toEqual([
      "Digital release on 19 Jan",
      "Cinema release on 30 Jun 2027",
      "Digital and physical release on 2 Feb",
      "No release date yet",
      null,
    ]);
  });
});

describe("episodesReadyChip", () => {
  it.each([
    [8, 9, "8 of 9 episodes ready"],
    [128, 1163, "128 of 1,163 episodes ready"],
    [3, 3, "3 episodes ready"],
    [1, 1, "1 episode ready"],
  ])("reads %i of %i as %j", (ready, aired, text) => {
    expect(episodesReadyChip(makeEpisodesReady(ready, aired))?.word).toBe(text);
  });
});

describe("nextEpisodeText", () => {
  const nowMs = Date.parse("2026-12-22T12:00:00");
  it.each([
    [9, "2026-12-25T12:00:00", "Next one Fri 25 Dec"],
    [0, "2026-12-25T12:00:00", "Starts Fri 25 Dec"],
    [9, null, null],
  ])("with %i aired and the next one at %s reads %j", (aired, next, text) => {
    expect(nextEpisodeText({ aired, next_airs_at: next }, nowMs)).toBe(text);
  });
});

describe("portalChip", () => {
  const SERVED = {
    have: { tone: "available", word: "In library" },
    partial: { tone: "available", word: "8 of 9 ready" },
    downloading: { tone: "downloading", word: "Downloading" },
    requested: { tone: "upcoming", word: "Requested" },
    in_library: { tone: "upcoming", word: "Coming" },
    missing: null,
  } as const satisfies Record<MovieCardView["state"], unknown>;

  it.each(Object.entries(SERVED))("maps the served %s state", (state, expected) => {
    const title = {
      state: state as keyof typeof SERVED,
      requested_by_me: false,
      episodes: state === "partial" ? makeEpisodesReady(8, 9) : null,
    };
    expect(word(portalChip(title))).toEqual(expected);
  });

  it("says You requested for the caller's own request", () => {
    expect(word(portalChip({ state: "requested", requested_by_me: true, episodes: null }))).toEqual(
      {
        tone: "upcoming",
        word: "You requested",
      },
    );
  });

  it("adds the live percent to Downloading only", () => {
    const downloading = { requested_by_me: false, download_progress: 0.62 };
    expect([
      word(portalChip({ ...downloading, state: "downloading", episodes: null })),
      word(portalChip({ ...downloading, state: "partial", episodes: makeEpisodesReady(8, 9) })),
    ]).toEqual([
      { tone: "downloading", word: "Downloading 62%" },
      { tone: "available", word: "8 of 9 ready" },
    ]);
  });
});

describe("closedSeriesChip", () => {
  it.each([
    ["have", { tone: "available", word: "In library" }],
    ["downloading", { tone: "downloading", word: "Downloading" }],
    ["requested", { tone: "upcoming", word: "Requested" }],
    ["in_library", { tone: "upcoming", word: "Coming" }],
    ["missing", { tone: "upcoming", word: "Coming" }],
  ] as const)("reads the served %s state", (state, expected) => {
    expect(word(closedSeriesChip({ state, requested_by_me: false, episodes: null }))).toEqual(
      expected,
    );
  });

  it("says You requested for the caller's own request", () => {
    expect(
      word(closedSeriesChip({ state: "requested", requested_by_me: true, episodes: null })),
    ).toEqual({
      tone: "upcoming",
      word: "You requested",
    });
  });

  it("adds the live percent to Downloading", () => {
    expect(
      word(
        closedSeriesChip({
          state: "downloading",
          requested_by_me: false,
          download_progress: 0.4,
          episodes: null,
        }),
      ),
    ).toEqual({ tone: "downloading", word: "Downloading 40%" });
  });
});

describe("portalSeasonChip", () => {
  it.each([
    [
      { episodes: makeEpisodesReady(5, 6), requested: true, wanted: true },
      { tone: "available", word: "5 of 6 episodes ready" },
    ],
    [
      { episodes: makeEpisodesReady(0, 6), requested: true, wanted: true },
      { tone: "upcoming", word: "Requested" },
    ],
    [
      { episodes: makeEpisodesReady(0, 6), requested: false, wanted: true },
      { tone: "upcoming", word: "Coming" },
    ],
    [{ episodes: null, requested: false, wanted: false }, null],
  ])("maps the season %o", (season, expected) => {
    expect(word(portalSeasonChip(season))).toEqual(expected);
  });
});
