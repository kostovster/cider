import { CircleCheck, Download, X } from "lucide-react";
import { describe, expect, it } from "vitest";

import type { EpisodeHistoryView, SeriesView } from "@/lib/api";
import { SEASON_PICK_REPLACES, SERIES_PICK_REPLACES } from "@/lib/releaseHeading";
import type { ReleaseTarget } from "@/components/blocks/release-picker";
import { makeEpisodeView, makeSeasonDetailView, makeSeriesView } from "@/test/fixtures";
import {
  comingWords,
  historyEntry,
  openSeasonId,
  pickerReplaces,
  pickerSubject,
  refreshMessage,
  seasonEpisodes,
  seasonOrder,
} from "@/routes/admin/series/series-state";

describe("seasonOrder", () => {
  it("puts the newest season first and the specials last, leaving the served list as it is", () => {
    const served = [1, 0, 3, 2].map((number) => makeSeasonDetailView({ id: number, number }));

    expect(seasonOrder(served).map((season) => season.number)).toEqual([3, 2, 1, 0]);
    expect(served.map((season) => season.number)).toEqual([1, 0, 3, 2]);
  });
});

describe("seasonEpisodes", () => {
  it("gives a season's own episodes by number", () => {
    const episodes = [
      makeEpisodeView({ id: 1, season_id: 7, number: 10 }),
      makeEpisodeView({ id: 2, season_id: 8, number: 1 }),
      makeEpisodeView({ id: 3, season_id: 7, number: 2 }),
    ];

    expect(seasonEpisodes(episodes, 7).map((episode) => episode.id)).toEqual([3, 1]);
  });
});

describe("openSeasonId", () => {
  const nextIn = (season_number: number): Partial<SeriesView> => ({
    next_airing: { at: "2099-01-01T12:00:00Z", season_number, episode_number: 9 },
  });

  it.each([
    {
      rule: "the season of the linked episode before any other",
      series: nextIn(2),
      wanted: [3],
      filed: [2],
      linkedEpisodeId: 1,
      open: 1,
    },
    {
      rule: "the season airing next, with a link to no episode of the series",
      series: nextIn(2),
      wanted: [3],
      filed: [1],
      linkedEpisodeId: 99,
      open: 2,
    },
    {
      rule: "the newest with a wanted episode, with nothing airing",
      series: {},
      wanted: [1, 2],
      filed: [3],
      linkedEpisodeId: null,
      open: 2,
    },
    {
      rule: "the newest with a wanted episode, with the next airing in a season not listed",
      series: nextIn(5),
      wanted: [1, 2],
      filed: [3],
      linkedEpisodeId: null,
      open: 2,
    },
    {
      rule: "the newest with a file, with nothing wanted",
      series: {},
      wanted: [],
      filed: [1, 2],
      linkedEpisodeId: null,
      open: 2,
    },
    {
      rule: "the newest, with nothing on disk either",
      series: {},
      wanted: [],
      filed: [],
      linkedEpisodeId: null,
      open: 4,
    },
  ])("opens $rule", ({ series, wanted, filed, linkedEpisodeId, open }) => {
    const numbers = [4, 3, 2, 1];
    const openId = openSeasonId({
      series: makeSeriesView(series),
      newestFirst: numbers.map((number) =>
        makeSeasonDetailView({
          id: number,
          number,
          downloaded_episodes: filed.includes(number) ? 1 : 0,
        }),
      ),
      episodes: numbers.map((number) =>
        makeEpisodeView({
          id: number,
          season_id: number,
          monitored: wanted.includes(number),
          state: filed.includes(number) ? "available" : "missing",
        }),
      ),
      linkedEpisodeId,
    });

    expect(openId).toBe(open);
  });

  it("opens none of a series without seasons", () => {
    const openId = openSeasonId({
      series: makeSeriesView(),
      newestFirst: [],
      episodes: [],
      linkedEpisodeId: null,
    });

    expect(openId).toBeUndefined();
  });
});

describe("comingWords", () => {
  const now = new Date(2026, 10, 11, 12);
  const next = {
    at: new Date(2026, 10, 13, 21).toISOString(),
    season_number: 2,
    episode_number: 9,
  };

  it.each([
    { what: "the next episode", series: { next_airing: next }, words: "S2E9 airs Fri 13 Nov" },
    {
      what: "the next episode over an announced season",
      series: { next_airing: next, announced_season: 3 },
      words: "S2E9 airs Fri 13 Nov",
    },
    {
      what: "an announced season with no date",
      series: { announced_season: 3 },
      words: "Season 3 announced, no date yet",
    },
    {
      what: "the announced season when the next episode's day cannot be read",
      series: { next_airing: { ...next, at: "soon" }, announced_season: 3 },
      words: "Season 3 announced, no date yet",
    },
    {
      what: "nothing of an episode that has aired since it was served",
      series: { next_airing: { ...next, at: now.toISOString() } },
      words: null,
    },
    { what: "nothing when nothing is to come", series: {}, words: null },
  ])("says $what", ({ series, words }) => {
    expect(comingWords(makeSeriesView(series), now)).toBe(words);
  });
});

describe("the release picker", () => {
  const seasons = [
    makeSeasonDetailView({ id: 10, number: 0 }),
    makeSeasonDetailView({ id: 11, number: 1, downloaded_episodes: 1 }),
    makeSeasonDetailView({ id: 12, number: 2 }),
  ];
  const episodes = [
    makeEpisodeView({
      id: 1,
      season_id: 11,
      number: 1,
      title: "Half Loop",
      has_file: true,
      quality: "WebDl1080p",
    }),
    makeEpisodeView({ id: 2, season_id: 12, number: 3, title: null }),
    makeEpisodeView({ id: 3, season_id: 99, number: 1 }),
  ];
  const series: ReleaseTarget = { kind: "series", id: 1 };
  const season = (seasonNumber: number): ReleaseTarget => ({
    kind: "season",
    seriesId: 1,
    seasonNumber,
  });
  const episode = (episodeId: number): ReleaseTarget => ({
    kind: "episode",
    seriesId: 1,
    episodeId,
  });

  it.each([
    { what: "nothing, while it is closed", target: null, subject: "Severance" },
    { what: "the series", target: series, subject: "Severance" },
    { what: "a season", target: season(2), subject: "Severance · season 2 packs" },
    { what: "the specials", target: season(0), subject: "Severance · specials packs" },
    { what: "an episode", target: episode(1), subject: "Severance · S1E1 · Half Loop" },
    { what: "an episode without a title", target: episode(2), subject: "Severance · S2E3" },
    { what: "an episode of no listed season", target: episode(3), subject: "Severance" },
    { what: "an episode not listed", target: episode(4), subject: "Severance" },
  ])("is about $subject when it lists $what", ({ target, subject }) => {
    expect(pickerSubject({ series: makeSeriesView(), seasons, episodes, target })).toBe(subject);
  });

  it.each([
    { what: "a series holding files", target: series, line: SERIES_PICK_REPLACES },
    { what: "a season holding files", target: season(1), line: SEASON_PICK_REPLACES },
    { what: "a season holding none", target: season(2), line: undefined },
    { what: "a season not listed", target: season(3), line: undefined },
    {
      what: "an episode holding a file",
      target: episode(1),
      line: "A copy you pick replaces your WEB-DL 1080p.",
    },
    { what: "an episode holding none", target: episode(2), line: undefined },
    { what: "an episode not listed", target: episode(4), line: undefined },
  ])("says what a pick replaces for $what", ({ target, line }) => {
    expect(pickerReplaces({ seasons, episodes, target })).toBe(line);
  });

  it("says nothing of replacing for a series holding no file", () => {
    const empty = seasons.map((held) => ({ ...held, downloaded_episodes: 0 }));

    expect(pickerReplaces({ seasons: empty, episodes, target: series })).toBeUndefined();
  });
});

describe("historyEntry", () => {
  const row: EpisodeHistoryView = {
    id: 5,
    episode_id: 1,
    event: "imported",
    created_at: "2026-11-01T10:00:00Z",
    quality: "WebDl1080p",
    release_title: "Severance.S01E01.1080p.WEB-DL",
  };
  const episode = makeEpisodeView({ id: 1, season_id: 11, number: 1, title: "Half Loop" });
  const listed = {
    episodesById: new Map([[episode.id, episode]]),
    seasonsById: new Map([[11, makeSeasonDetailView({ id: 11, number: 1 })]]),
  };
  const wide = { ...listed, phone: false };

  it("names the event, its episode, its release and its quality on the wide layout", () => {
    expect(historyEntry(row, wide)).toEqual({
      id: 5,
      icon: CircleCheck,
      iconClassName: "text-status-available",
      title: "Imported S1E1 · Half Loop",
      release: "Severance.S01E01.1080p.WEB-DL",
      detail: "WEB-DL 1080p",
      at: "2026-11-01T10:00:00Z",
    });
  });

  it("names the event and its episode's code alone on the phone", () => {
    expect(historyEntry({ ...row, event: "grabbed" }, { ...listed, phone: true })).toEqual({
      id: 5,
      icon: Download,
      iconClassName: "text-status-downloading",
      title: "Grabbed S1E1",
      release: null,
      detail: null,
      at: "2026-11-01T10:00:00Z",
    });
  });

  it("says in plain words why a download failed, in place of its quality", () => {
    const failed = {
      ...row,
      event: "failed",
      error: "stalled: no download progress within the stall TTL",
      release_title: null,
    };

    expect(historyEntry(failed, wide)).toEqual({
      id: 5,
      icon: X,
      iconClassName: "text-status-failed",
      title: "Failed S1E1 · Half Loop",
      release: null,
      detail: "Stopped moving",
      at: "2026-11-01T10:00:00Z",
    });
  });

  it.each([
    {
      what: "an episode not listed",
      facts: { ...wide, episodesById: new Map() },
      title: "Imported",
    },
    {
      what: "an episode of no listed season",
      facts: { ...wide, seasonsById: new Map() },
      title: "Imported · Half Loop",
    },
  ])("leaves the code out for $what", ({ facts, title }) => {
    expect(historyEntry(row, facts).title).toBe(title);
  });
});

describe("refreshMessage", () => {
  it.each([
    [0, 0, "Metadata refreshed"],
    [1, 0, "Metadata refreshed: 1 new season"],
    [0, 1, "Metadata refreshed: 1 new episode"],
    [2, 8, "Metadata refreshed: 2 new seasons, 8 new episodes"],
  ])("with %i new seasons and %i new episodes reads %j", (new_seasons, new_episodes, message) => {
    expect(refreshMessage({ series: makeSeriesView(), new_seasons, new_episodes })).toBe(message);
  });
});
