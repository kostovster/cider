import { describe, expect, it } from "vitest";

import { airDay, episodeNote, episodeRange, missingSentence, removalWord } from "@/lib/seriesMeta";
import { makeEpisodeView, makeSeasonDetailView } from "@/test/fixtures";

const NOW = new Date(2026, 10, 11, 12);

describe("airDay", () => {
  it("reads an aired day plainly and one still to air with its weekday", () => {
    expect(airDay({ aired_at: new Date(2026, 8, 18, 21).toISOString() }, NOW)).toBe("18 Sep");
    expect(airDay({ aired_at: new Date(2026, 10, 13, 21).toISOString() }, NOW)).toBe("Fri 13 Nov");
    expect(airDay({ aired_at: null }, NOW)).toBeNull();
  });
});

describe("episodeNote", () => {
  const base = {
    removal: null,
    best_quality_reached: false,
    quality: null,
    seeks_better_copy: false,
  };

  it.each([
    {
      after_watching: true,
      quality: "WebDl1080p",
      note: "Had WEB-DL 1080p · removed after watching 1 Oct",
      phone: "removed after watching",
    },
    {
      after_watching: true,
      quality: null,
      note: "Removed after watching 1 Oct",
      phone: "removed after watching",
    },
    {
      after_watching: false,
      quality: "WebDl2160p",
      note: "Had WEB-DL 2160p · deleted 1 Oct",
      phone: "deleted 1 Oct",
    },
    { after_watching: false, quality: null, note: "Deleted 1 Oct", phone: "deleted 1 Oct" },
  ])("says how the file went: $note", ({ after_watching, quality, note, phone }) => {
    const removal = { at: new Date(2026, 9, 1, 12).toISOString(), quality, after_watching };
    expect(episodeNote({ ...base, removal }, NOW)).toBe(note);
    expect(removalWord(removal, NOW)).toBe(phone);
  });

  it("says the file is the best quality, naming it when known", () => {
    const finished = { ...base, best_quality_reached: true };
    expect(episodeNote({ ...finished, quality: "WebDl2160p" }, NOW)).toBe(
      "WEB-DL 2160p · best quality",
    );
    expect(episodeNote(finished, NOW)).toBe("Best quality reached");
  });

  it("says cider is looking for a better copy of the file", () => {
    expect(episodeNote({ ...base, quality: "WebDl1080p", seeks_better_copy: true }, NOW)).toBe(
      "Looking for a better copy",
    );
  });

  it("says nothing otherwise", () => {
    expect(episodeNote(base, NOW)).toBeNull();
  });
});

describe("episodeRange", () => {
  it.each([
    [[8], "E8"],
    [[8, 9, 10], "E8 to E10"],
    [[2, 5, 8], "E2, E5 and E8"],
  ])("words %o as %s", (numbers, expected) => {
    expect(episodeRange(numbers)).toBe(expected);
  });
});

describe("missingSentence", () => {
  const seasons = [
    makeSeasonDetailView({ id: 1, number: 1 }),
    makeSeasonDetailView({ id: 2, number: 2 }),
  ];

  it("names the season when every missing episode is in one", () => {
    const episodes = [8, 9, 10].map((n) => makeEpisodeView({ id: n, number: n, season_id: 1 }));
    expect(missingSentence({ series: { missing_episodes: 3 }, seasons, episodes })).toBe(
      "3 episodes of Season 1 missing",
    );
  });

  it("counts across seasons without naming one, and says nothing when none is missing", () => {
    const episodes = [
      makeEpisodeView({ id: 1, season_id: 1 }),
      makeEpisodeView({ id: 2, season_id: 2 }),
    ];
    expect(missingSentence({ series: { missing_episodes: 2 }, seasons, episodes })).toBe(
      "2 episodes missing",
    );
    expect(missingSentence({ series: { missing_episodes: 0 }, seasons, episodes })).toBeNull();
  });

  it.each([
    {
      mix: "one missing, one downloading in another season",
      served: 1,
      states: [
        [1, "missing"],
        [2, "downloading"],
      ],
      expected: "1 episode of Season 1 missing",
    },
    {
      mix: "one missing, one downloading in the same season",
      served: 1,
      states: [
        [1, "missing"],
        [1, "downloading"],
      ],
      expected: "1 episode of Season 1 missing",
    },
    {
      mix: "every missing episode downloading",
      served: 0,
      states: [
        [1, "downloading"],
        [2, "downloading"],
      ],
      expected: null,
    },
  ] as const)("follows the served state with $mix", ({ served, states, expected }) => {
    const episodes = states.map(([seasonId, state], i) =>
      makeEpisodeView({ id: i + 1, number: i + 1, season_id: seasonId, state }),
    );
    expect(missingSentence({ series: { missing_episodes: served }, seasons, episodes })).toBe(
      expected,
    );
  });
});

describe("missingSentence with an episode downloading", () => {
  it("never pins the served count on a season that holds only part of it", () => {
    const seasons = [
      makeSeasonDetailView({ id: 1, number: 1 }),
      makeSeasonDetailView({ id: 2, number: 2 }),
    ];
    // GET /api/series/{id} counts S2E1 in missing_episodes (monitored, aired, no file),
    // while GET /api/series/{id}/episodes serves it as `downloading`.
    const episodes = [
      makeEpisodeView({ id: 1, number: 1, season_id: 1, state: "missing" }),
      makeEpisodeView({ id: 2, number: 1, season_id: 2, state: "downloading" }),
    ];
    expect(missingSentence({ series: { missing_episodes: 2 }, seasons, episodes })).not.toBe(
      "2 episodes of Season 1 missing",
    );
  });
});
