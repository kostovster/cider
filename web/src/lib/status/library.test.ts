import { describe, expect, it } from "vitest";

import type { AlbumView, ArtistView, LibraryState, SeriesView, TrackView } from "@/lib/api";
import {
  albumChip,
  albumStateChip,
  artistChip,
  episodeChip,
  isMissing,
  KEEPS_ITS_FILE,
  libraryChip,
  movieChip,
  releaseDayChip,
  seriesChip,
} from "@/lib/status/library";
import { makeAlbum, makeArtist, makeSeriesView } from "@/test/fixtures";
import { word } from "@/test/status";

describe("libraryChip", () => {
  // `satisfies` makes a state the server adds without a row here fail to compile.
  const SERVED = {
    available: { tone: "available", word: "Available" },
    missing: { tone: "missing", word: "Missing" },
    downloading: { tone: "downloading", word: "Downloading" },
    upcoming: { tone: "upcoming", word: "Upcoming" },
    optional: { tone: "off", word: "Optional" },
  } as const satisfies Record<LibraryState | TrackView["state"], unknown>;

  it.each(Object.entries(SERVED))(
    "maps the served %s state to its tone and word",
    (state, expected) => {
      expect(word(libraryChip(state as keyof typeof SERVED))).toEqual(expected);
    },
  );

  it("adds the percent to a downloading state's word", () => {
    expect(word(libraryChip("downloading", { progress: 0.624 }))).toEqual({
      tone: "downloading",
      word: "Downloading 62%",
    });
  });

  it("adds no percent to a state that is not downloading", () => {
    expect(word(libraryChip("missing", { progress: 0.5 }))).toEqual({
      tone: "missing",
      word: "Missing",
    });
  });

  it("keeps the state's tone under a word of the screen's own", () => {
    expect(word(libraryChip("available", { word: "Have · 1080p", progress: 0.3 }))).toEqual({
      tone: "available",
      word: "Have · 1080p",
    });
  });
});

describe("isMissing", () => {
  it("leaves out what is not monitored, which the served state does not", () => {
    expect([
      isMissing({ state: "missing", monitored: true }),
      isMissing({ state: "missing", monitored: false }),
      isMissing({ state: "upcoming", monitored: true }),
    ]).toEqual([true, false, false]);
  });
});

describe("artistChip", () => {
  const artist = (overrides: Partial<ArtistView>) =>
    makeArtist({
      state: "available",
      held_album_count: 18,
      complete_album_count: 17,
      ...overrides,
    });
  const missing = [
    { id: 1, title: "Redux", missing_tracks: 2 },
    { id: 2, title: "Undo", missing_tracks: 12 },
  ];

  it.each([
    [
      "downloading, whatever it holds",
      artist({ state: "downloading", missing_albums: missing }),
      { tone: "downloading", word: "Downloading 45%" },
    ],
    [
      "missing albums",
      artist({ state: "missing", missing_albums: missing }),
      { tone: "missing", word: "2 incomplete" },
    ],
    ["nothing held", artist({ held_album_count: 0, complete_album_count: 0 }), null],
    [
      "every held album whole, none monitored",
      artist({ complete_album_count: 18, monitored: false }),
      { tone: "available", word: "Complete" },
    ],
    [
      "a held album in part that nothing seeks",
      artist({ state: "upcoming" }),
      { tone: "available", word: "17 of 18 complete" },
    ],
  ] as const)("words an artist with %s", (_, view, expected) => {
    expect(word(artistChip(view, { progress: 0.45 }))).toEqual(expected);
  });
});

const NOW_MS = Date.parse("2026-12-22T12:00:00Z");
const PAST = "2026-01-01T00:00:00Z";
const AHEAD = "2027-02-01T00:00:00Z";

function album(overrides: Partial<AlbumView>): AlbumView {
  return makeAlbum({ track_count: 13, have_track_count: 0, released_at: PAST, ...overrides });
}

const ALBUM_ROWS = [
  [
    "downloading",
    album({ state: "downloading", have_track_count: 12 }),
    { tone: "downloading", word: "Downloading 45%" },
  ],
  [
    "held whole, not monitored",
    album({ state: "available", have_track_count: 13, monitored: false }),
    { tone: "available", word: "Complete" },
  ],
  [
    "with nothing on disk, not monitored",
    album({ state: "upcoming", track_count: 0, monitored: false }),
    { tone: "off", word: "Not in library" },
  ],
  [
    "with a release date ahead",
    album({ state: "upcoming", released_at: AHEAD, track_count: 0 }),
    { tone: "upcoming", word: "Upcoming" },
  ],
  [
    "whose tracks are not listed yet",
    album({ state: "upcoming", track_count: 0 }),
    { tone: "upcoming", word: "No track list yet" },
  ],
  [
    "with no track list, not monitored, ahead of its release",
    album({ state: "upcoming", released_at: AHEAD, track_count: 0, monitored: false }),
    { tone: "off", word: "Not in library" },
  ],
  [
    "with nothing on disk, monitored",
    album({ state: "missing" }),
    { tone: "missing", word: "Missing" },
  ],
  [
    "with nothing on disk, not monitored, served missing",
    album({ state: "missing", monitored: false }),
    { tone: "off", word: "Not in library" },
  ],
  [
    "of optional tracks alone, none on disk, monitored",
    album({ state: "upcoming" }),
    { tone: "off", word: "Not in library" },
  ],
] as const;

describe("albumChip", () => {
  it.each([
    ...ALBUM_ROWS,
    [
      "missing a track",
      album({ state: "missing", have_track_count: 12 }),
      { tone: "missing", word: "12 of 13 tracks" },
    ],
    [
      "held in part, not monitored",
      album({ state: "missing", have_track_count: 12, monitored: false }),
      { tone: "available", word: "12 of 13 tracks" },
    ],
    [
      "holding some of its tracks, all optional",
      album({ state: "available", have_track_count: 2, track_count: 6 }),
      { tone: "available", word: "2 of 6 tracks" },
    ],
  ] as const)("words an album %s", (_, view, expected) => {
    expect(word(albumChip(view, { progress: 0.45, nowMs: NOW_MS }))).toEqual(expected);
  });

  it("says Upcoming only of an album with a release date ahead", () => {
    const undated = album({ state: "upcoming", released_at: null, track_count: 0 });

    expect(
      [PAST, null, AHEAD].map(
        (released_at) =>
          albumChip({ ...undated, released_at }, { progress: null, nowMs: NOW_MS }).word,
      ),
    ).toEqual(["No track list yet", "No track list yet", "Upcoming"]);
  });
});

describe("albumStateChip", () => {
  it.each([
    ...ALBUM_ROWS,
    [
      "missing a track",
      album({ state: "missing", have_track_count: 12 }),
      { tone: "missing", word: "Missing" },
    ],
    [
      "held in part, not monitored",
      album({ state: "missing", have_track_count: 12, monitored: false }),
      { tone: "missing", word: "Missing" },
    ],
    [
      "holding some of its tracks, all optional",
      album({ state: "available", have_track_count: 2, track_count: 6 }),
      { tone: "missing", word: "Missing" },
    ],
    [
      "held in part before its release",
      album({ state: "upcoming", have_track_count: 2, released_at: AHEAD }),
      { tone: "missing", word: "Missing" },
    ],
  ] as const)("words the page of an album %s", (_, view, expected) => {
    expect(word(albumStateChip(view, { progress: 0.45, nowMs: NOW_MS }))).toEqual(expected);
  });
});

describe("seriesChip", () => {
  const series = (overrides: Partial<SeriesView>) =>
    makeSeriesView({ downloaded_episodes: 1, total_episodes: 39, ...overrides });

  it.each([
    [
      "downloading",
      series({ state: "downloading" }),
      { tone: "downloading", word: "Downloading 40%" },
    ],
    [
      "that lists no episode",
      series({ state: "upcoming", downloaded_episodes: 0, total_episodes: 0 }),
      { tone: "off", word: "No episodes yet" },
    ],
    [
      "with only episodes to air",
      series({ state: "upcoming", downloaded_episodes: 0 }),
      { tone: "upcoming", word: "Upcoming" },
    ],
    [
      "held whole, not monitored",
      series({ state: "available", downloaded_episodes: 39, monitored: false }),
      { tone: "available", word: "Complete" },
    ],
    [
      "held whole, missing a special",
      series({ state: "missing", downloaded_episodes: 39 }),
      { tone: "available", word: "Complete" },
    ],
    [
      "that lists only a special, missing",
      series({ state: "missing", downloaded_episodes: 0, total_episodes: 0 }),
      { tone: "off", word: "No episodes yet" },
    ],
    [
      "missing an episode",
      series({ state: "missing" }),
      { tone: "missing", word: "1 of 39 episodes" },
    ],
    [
      "missing every episode",
      series({ state: "missing", downloaded_episodes: 0, total_episodes: 1 }),
      { tone: "missing", word: "0 of 1 episode" },
    ],
    [
      "held in part, not monitored",
      series({ state: "missing", monitored: false }),
      { tone: "available", word: "1 of 39 episodes" },
    ],
    [
      "with nothing on disk, not monitored",
      series({ state: "upcoming", monitored: false, downloaded_episodes: 0, total_episodes: 24 }),
      { tone: "off", word: "0 of 24 episodes" },
    ],
  ] as const)("words a series %s", (_, view, expected) => {
    expect(word(seriesChip(view, { progress: 0.4 }))).toEqual(expected);
  });
});

describe("episodeChip", () => {
  const removal = { at: "2026-12-11T12:00:00Z", quality: null, after_watching: false };

  it.each([
    [
      { state: "available", monitored: false, has_file: true, removal: null },
      { tone: "available", word: "Available" },
    ],
    [
      { state: "missing", monitored: true, has_file: false, removal: null },
      { tone: "missing", word: "Missing" },
    ],
    [
      { state: "missing", monitored: true, has_file: false, removal },
      { tone: "missing", word: "Missing" },
    ],
    [
      { state: "upcoming", monitored: true, has_file: false, removal: null },
      { tone: "upcoming", word: "Upcoming" },
    ],
    [
      { state: "missing", monitored: false, has_file: false, removal },
      { tone: "off", word: "Deleted" },
    ],
    [
      { state: "missing", monitored: false, has_file: false, removal: null },
      { tone: "off", word: "Not monitored" },
    ],
    [
      { state: "upcoming", monitored: false, has_file: false, removal: null },
      { tone: "off", word: "Not monitored" },
    ],
    [
      { state: "downloading", monitored: false, has_file: false, removal: null },
      { tone: "downloading", word: "Downloading" },
    ],
    [
      { state: "downloading", monitored: false, has_file: false, removal },
      { tone: "downloading", word: "Downloading" },
    ],
  ] as const)("words %o as %o", (episode, expected) => {
    expect(word(episodeChip(episode))).toEqual(expected);
  });
});

describe("movieChip", () => {
  it("says In cinemas of a movie out there alone, else its served state", () => {
    const since = "2026-12-18T00:00:00Z";
    expect([
      word(movieChip({ state: "missing", only_in_cinemas_since: since })),
      word(movieChip({ state: "missing", only_in_cinemas_since: null })),
      word(movieChip({ state: "downloading", only_in_cinemas_since: null }, { progress: 0.45 })),
    ]).toEqual([
      { tone: "upcoming", word: "In cinemas" },
      { tone: "missing", word: "Missing" },
      { tone: "downloading", word: "Downloading 45%" },
    ]);
  });
});

describe("releaseDayChip", () => {
  const nowMs = Date.parse("2026-11-16T12:00:00");

  it("dates the day searching starts on the upcoming tone, and an undated gate off", () => {
    expect(releaseDayChip({ release: "digital", opens_at: "2026-12-03T12:00:00" }, nowMs)).toEqual({
      tone: "upcoming",
      word: "3 Dec",
    });
    expect(releaseDayChip({ release: "digital", opens_at: "2027-01-06T12:00:00" }, nowMs)).toEqual({
      tone: "upcoming",
      word: "6 Jan",
    });
    expect(releaseDayChip({ release: null, opens_at: null }, nowMs)).toEqual({
      tone: "off",
      word: "No date",
    });
  });
});

describe("the fixed chip of a track", () => {
  it("says that it keeps its file, on the available tone", () => {
    expect(word(KEEPS_ITS_FILE)).toEqual({ tone: "available", word: "Keeps its file" });
  });
});
