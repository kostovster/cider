import { describe, expect, it } from "vitest";

import type { LibraryState, MovieView } from "@/lib/api";
import { dayKey } from "@/lib/calendarDates";
import {
  keeps,
  phoneLines,
  rowChip,
  rowLine,
  rowReason,
  rowTitle,
  splitAtDay,
  stillMissing,
  upcomingDays,
  type UpcomingRow,
} from "@/lib/upcoming";
import {
  makeCalendarAlbum,
  makeCalendarEntry,
  makeCalendarMovie,
  makeEpisodeView,
  makeMovie,
  makeSeriesView,
} from "@/test/fixtures";
import { makeUpcomingMockup } from "@/test/mockups/upcoming";

// The drawn today, Wed 11 Nov 2026, mid-morning.
const NOW = new Date(2026, 10, 11, 10, 0);

function rowsOn(days: ReturnType<typeof upcomingDays>, offset: number): readonly UpcomingRow[] {
  const key = dayKey(new Date(2026, 10, 11 + offset));
  return days.find(({ day }) => dayKey(day) === key)?.rows ?? [];
}

function missingMovie(view: Partial<MovieView>): UpcomingRow {
  return {
    kind: "movie",
    item: makeCalendarMovie({
      movie: makeMovie({ state: "missing", last_search_at: NOW.toISOString(), ...view }),
      search: { kind: "open" },
    }),
  };
}

function dropOf(first: LibraryState, second: LibraryState): UpcomingRow {
  const episode = (id: number, state: LibraryState) =>
    makeCalendarEntry({
      season_number: 1,
      season_episode_count: 2,
      series: makeSeriesView({ network: "HBO" }),
      episode: makeEpisodeView({ id, number: id, state }),
    });
  return { kind: "drop", episodes: [episode(1, first), episode(2, second)] };
}

describe("upcomingDays", () => {
  it("groups the mockup's next 4 weeks into its nine days, in order", () => {
    const days = upcomingDays(makeUpcomingMockup(NOW).next);
    expect(days.map(({ day }) => day.getDate())).toEqual([11, 13, 17, 19, 20, 25, 27, 4, 8]);
    expect(days.map(({ rows }) => rows.length)).toEqual([1, 2, 1, 1, 3, 2, 2, 2, 2]);
  });

  it("lists a season's episodes airing on one day as one drop", () => {
    const [drop] = rowsOn(upcomingDays(makeUpcomingMockup(NOW).next), 8);
    expect(drop?.kind).toBe("drop");
    expect(drop && rowTitle(drop)).toBe("The Altruists");
    expect(drop && rowLine(drop, { now: NOW })).toBe("Season 1 · all 8 episodes · Netflix");
  });

  it("keeps two series airing on one day as two rows", () => {
    const rows = rowsOn(upcomingDays(makeUpcomingMockup(NOW).next), 2);
    expect(rows.map((row) => [row.kind, rowTitle(row)])).toEqual([
      ["episode", "Tulsa King"],
      ["episode", "MobLand"],
    ]);
  });
});

describe("rowLine", () => {
  const days = upcomingDays(makeUpcomingMockup(NOW).next);
  const line = (offset: number, index = 0) => {
    const row = rowsOn(days, offset)[index];
    return row ? rowLine(row, { now: NOW }) : undefined;
  };

  it("names an episode's code, title and network, or its number when it has no title", () => {
    expect(line(2)).toBe("S4E5 · Dinosaurs · Paramount+");
    expect(line(9, 2)).toBe("S2E10 · Episode 10 · Paramount+");
  });

  it("says when cider starts searching for a movie", () => {
    expect(line(9)).toBe("In cinemas · searching starts that day");
    expect(line(27)).toBe("Digital release · searching starts that day");
    expect(line(6)).toBe("Digital and physical release · you already have it");
  });

  it("says since when a movie is out in cinemas alone, on its cinema day and on a later release's", () => {
    const cinemaDay = makeCalendarMovie({
      movie: makeMovie({
        state: "missing",
        only_in_cinemas_since: NOW.toISOString(),
        last_search_at: null,
      }),
      release: "cinema",
      date: NOW.toISOString(),
      search: { kind: "open" },
    });
    expect(rowLine({ kind: "movie", item: cinemaDay }, { now: NOW })).toBe(
      "In cinemas since 11 Nov · cider already searches for it",
    );
    expect(line(27, 1)).toBe(
      "Digital release · in cinemas since 30 Oct · cider already searches for it, last searched today",
    );
  });

  it("names an album's kind, its tracks and that cider watches it", () => {
    expect(line(16, 1)).toBe("Album · 10 tracks · monitored automatically");
    expect(line(23, 1)).toBe("EP · 4 tracks · monitored automatically");
  });

  it("says why a movie waits on another release, and when no date is known", () => {
    const waiting = makeCalendarMovie({
      release: "cinema",
      date: new Date(2026, 10, 20).toISOString(),
      search: { kind: "on", release: "digital", at: new Date(2026, 11, 8).toISOString() },
    });
    expect(rowLine({ kind: "movie", item: waiting }, { now: NOW })).toBe(
      "In cinemas · searching starts 8 Dec, with its digital release",
    );
    expect(
      rowLine(
        { kind: "movie", item: makeCalendarMovie({ search: { kind: "undated" } }) },
        { now: NOW },
      ),
    ).toBe("Digital release · searching starts once a release date is known");
  });

  it("words every release a movie comes out in and every release its search waits for", () => {
    const releases = ["cinema", "digital", "physical", "digital_and_physical"] as const;
    const lineOf = (release: (typeof releases)[number], awaited: (typeof releases)[number]) =>
      rowLine(
        {
          kind: "movie",
          item: makeCalendarMovie({
            release,
            date: new Date(2026, 10, 20).toISOString(),
            search: { kind: "on", release: awaited, at: new Date(2026, 11, 8).toISOString() },
          }),
        },
        { now: NOW },
      );

    expect(releases.map((release) => lineOf(release, "digital"))).toEqual([
      "In cinemas · searching starts 8 Dec, with its digital release",
      "Digital release · searching starts 8 Dec, with its digital release",
      "Physical release · searching starts 8 Dec, with its digital release",
      "Digital and physical release · searching starts 8 Dec, with its digital release",
    ]);
    expect(releases.map((awaited) => lineOf("cinema", awaited))).toEqual([
      "In cinemas · searching starts 8 Dec, when it reaches cinemas",
      "In cinemas · searching starts 8 Dec, with its digital release",
      "In cinemas · searching starts 8 Dec, with its physical release",
      "In cinemas · searching starts 8 Dec, with its digital and physical release",
    ]);
  });

  it("says a drop holds all its season's episodes only when it does", () => {
    const drop = (season: number, count: number, season_episode_count: number): UpcomingRow => {
      const episode = (number: number) =>
        makeCalendarEntry({
          season_number: season,
          season_episode_count,
          series: makeSeriesView({ network: "Netflix" }),
          episode: makeEpisodeView({ id: number, number }),
        });
      const rest = Array.from({ length: count - 2 }, (_, i) => episode(i + 3));
      return { kind: "drop", episodes: [episode(1), episode(2), ...rest] };
    };
    expect(rowLine(drop(1, 8, 8), { now: NOW })).toBe("Season 1 · all 8 episodes · Netflix");
    expect(rowLine(drop(2, 2, 10), { now: NOW })).toBe("Season 2 · 2 episodes · Netflix");
    expect(rowLine(drop(0, 3, 3), { now: NOW })).toBe("Specials · all 3 episodes · Netflix");
  });

  it("leaves out a track count of none and an album cider does not watch", () => {
    const album = makeCalendarAlbum({ track_count: 0, monitored: false });
    expect(rowLine({ kind: "album", item: album }, { now: NOW })).toBe("EP");
  });
});

describe("rowReason", () => {
  it("says when a missing episode aired and when cider last searched for it", () => {
    const [today] = rowsOn(upcomingDays(makeUpcomingMockup(NOW).next), 0);
    expect(today && rowReason(today, { now: NOW })).toBe("aired today · last searched 08:04");
    expect(today && rowReason(today, { now: NOW, short: true })).toBe("aired today");
  });

  it("gives a missing movie's search as its reason, out of its line", () => {
    const row = missingMovie({ only_in_cinemas_since: null });
    expect([rowLine(row, { now: NOW }), rowReason(row, { now: NOW })]).toEqual([
      "Digital release",
      "cider already searches for it, last searched today",
    ]);
  });

  it("says nothing of the search for a movie that is downloading", () => {
    const row = missingMovie({ state: "downloading", only_in_cinemas_since: null });
    expect([rowLine(row, { now: NOW }), rowReason(row, { now: NOW })]).toEqual([
      "Digital release",
      null,
    ]);
  });

  it("gives no reason for a movie out in cinemas alone, whose line says its search", () => {
    const [, wildwood] = rowsOn(upcomingDays(makeUpcomingMockup(NOW).next), 27);
    expect(wildwood && rowReason(wildwood, { now: NOW })).toBeNull();
  });

  it("names the day of an older search, or none", () => {
    const entry = makeCalendarEntry({
      episode: makeEpisodeView({ state: "missing", aired_at: new Date(2026, 10, 9).toISOString() }),
    });
    expect(rowReason({ kind: "episode", item: entry }, { now: NOW })).toBe(
      "aired 9 Nov · not searched yet",
    );
    const searched = makeCalendarEntry({
      ...entry,
      last_search_at: new Date(2026, 10, 10, 22, 0).toISOString(),
    });
    expect(rowReason({ kind: "episode", item: searched }, { now: NOW })).toBe(
      "aired 9 Nov · last searched 10 Nov",
    );
  });

  it("reads the episode's own last search, not its series'", () => {
    const entry = makeCalendarEntry({
      episode: makeEpisodeView({ state: "missing", aired_at: new Date(2026, 10, 8).toISOString() }),
      last_search_at: new Date(2026, 10, 9, 22, 0).toISOString(),
      series: makeSeriesView({ last_search_at: new Date(2026, 10, 10, 22, 0).toISOString() }),
    });
    expect(rowReason({ kind: "episode", item: entry }, { now: NOW })).toBe(
      "aired 8 Nov · last searched 9 Nov",
    );
  });

  it("gives no reason for a row that is not missing", () => {
    const [upcoming] = rowsOn(upcomingDays(makeUpcomingMockup(NOW).next), 2);
    expect(upcoming && rowReason(upcoming, { now: NOW })).toBeNull();
  });
});

describe("phoneLines", () => {
  const days = upcomingDays(makeUpcomingMockup(NOW).next);

  it("keeps the network in the line of a row that shows no state", () => {
    const [drop] = rowsOn(days, 8);
    const [upcoming] = rowsOn(days, 2);
    expect([drop, upcoming].map((row) => row && phoneLines(row, NOW))).toEqual([
      { line: "Season 1 · all 8 episodes · Netflix", afterState: null },
      { line: "S4E5 · Dinosaurs · Paramount+", afterState: null },
    ]);
  });

  it("moves an arrived drop's network after its state, and leaves a missing episode's out", () => {
    const [missing] = rowsOn(days, 0);
    const arrived = dropOf("available", "available");
    expect([arrived, missing].map((row) => row && phoneLines(row, NOW))).toEqual([
      { line: "Season 1 · all 2 episodes", afterState: "HBO" },
      { line: "S29E5 · We Be Clubbin’", afterState: "aired today" },
    ]);
  });
});

describe("rowChip", () => {
  it("shows a state only when it says something other than that the release is coming", () => {
    const episode = (state: LibraryState): UpcomingRow => ({
      kind: "episode",
      item: makeCalendarEntry({ episode: makeEpisodeView({ state }) }),
    });
    const album = (state: LibraryState): UpcomingRow => ({
      kind: "album",
      item: makeCalendarAlbum({ state }),
    });
    const word = (row: UpcomingRow) => rowChip(row, { progress: null })?.word ?? null;

    expect([episode("upcoming"), episode("missing"), episode("available")].map(word)).toEqual([
      null,
      "Missing",
      "Available",
    ]);
    expect([album("upcoming"), album("available")].map(word)).toEqual([null, "Available"]);
    expect(word(missingMovie({ only_in_cinemas_since: null }))).toBe("Missing");
  });

  it("shows none for a movie out in cinemas alone", () => {
    expect(
      rowChip(missingMovie({ only_in_cinemas_since: NOW.toISOString() }), { progress: null }),
    ).toBeNull();
  });

  it("shows how far a download is, and the state alone where that is not known", () => {
    const row = missingMovie({ state: "downloading" });
    expect([0.45, null].map((progress) => rowChip(row, { progress })?.word)).toEqual([
      "Downloading 45%",
      "Downloading",
    ]);
  });

  it("shows a drop's state that comes first in the library order", () => {
    const progress = { progress: null };
    expect(rowChip(dropOf("available", "missing"), progress)?.word).toBe("Missing");
    expect(rowChip(dropOf("missing", "downloading"), progress)?.word).toBe("Downloading");
    expect(rowChip(dropOf("available", "upcoming"), progress)).toBeNull();
  });
});

describe("stillMissing", () => {
  it("keeps what never came, in the served order", () => {
    const episode = makeCalendarEntry({ episode: makeEpisodeView({ state: "missing" }) });
    const movie = makeCalendarMovie({ release: "digital", movie: makeMovie({ state: "missing" }) });
    const album = makeCalendarAlbum({ state: "missing" });
    expect(
      stillMissing([
        makeCalendarEntry({ episode: makeEpisodeView({ state: "available" }) }),
        movie,
        makeCalendarMovie({ movie: makeMovie({ state: "available" }) }),
        episode,
        makeCalendarAlbum({ state: "upcoming" }),
        album,
      ]),
    ).toEqual([movie, episode, album]);
  });

  it("leaves out a movie that only reached cinemas", () => {
    expect(stillMissing(makeUpcomingMockup(NOW).past)).toEqual([]);
  });
});

describe("splitAtDay", () => {
  it("splits the next 4 weeks at the end of their first 7 days", () => {
    const { before, from } = splitAtDay(makeUpcomingMockup(NOW).next, new Date(2026, 10, 18, 15));
    expect(upcomingDays(before).map(({ day }) => day.getDate())).toEqual([11, 13, 17]);
    expect(upcomingDays(from).map(({ day }) => day.getDate())).toEqual([19, 20, 25, 27, 4, 8]);
  });
});

describe("keeps", () => {
  it("keeps every release under All and one kind under the others", () => {
    const { next } = makeUpcomingMockup(NOW);
    const count = (lens: Parameters<typeof keeps>[0]) =>
      next.filter((item) => keeps(lens, item)).length;
    expect([count("all"), count("episodes"), count("movies"), count("albums")]).toEqual([
      30, 24, 4, 2,
    ]);
  });
});
