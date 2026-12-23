import { describe, expect, it } from "vitest";

import type {
  AdminRequestView,
  AlbumView,
  ArtistView,
  HardlinkStateView,
  LibraryState,
  RootFolderView,
  ScanRootView,
  SearchResultView,
  SeriesView,
  TrackView,
} from "@/lib/api";
import type { MovieCardView } from "@/lib/requestApi";
import {
  EMPTY_ROOT_FOLDER,
  makeAlbum,
  makeArtist,
  makeEpisodesReady,
  makeSeriesView,
} from "@/test/fixtures";
import {
  albumChip,
  albumStateChip,
  artistChip,
  BLOCKLISTED,
  CANT_EDIT,
  closedSeriesChip,
  connectionChip,
  DISABLED,
  episodeChip,
  factChip,
  hardlinkChip,
  clientChip,
  healthChip,
  isMissing,
  KEEPS_ITS_FILE,
  libraryChip,
  movieChip,
  inCinemasChip,
  nextEpisodeText,
  nextReleaseText,
  portalChip,
  portalSeasonChip,
  probeChip,
  episodesReadyChip,
  REFUSED,
  releaseDayChip,
  requestLine,
  rootFolderChip,
  scanChip,
  skippedFolders,
  seriesChip,
  sitOutChip,
  type ChipStatus,
} from "@/lib/status";

const word = (status: ChipStatus | null) =>
  status === null ? null : { tone: status.tone, word: status.word };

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

describe("healthChip", () => {
  it.each([
    ["healthy", { tone: "available", word: "Healthy" }],
    ["unhealthy", { tone: "failed", word: "Unhealthy" }],
    [null, { tone: "off", word: "Unknown" }],
    [undefined, { tone: "off", word: "Unknown" }],
    ["degraded", { tone: "missing", word: "Degraded" }],
  ] as const)("maps the served health %s", (health, expected) => {
    expect(word(healthChip(health))).toEqual(expected);
  });
});

describe("clientChip", () => {
  const answering = { enabled: true, health: "healthy", unread_since: null } as const;
  it.each([
    ["one that answers", {}, { tone: "available", word: "Healthy" }],
    [
      "one with a fault a Test found",
      { health: "unhealthy" },
      { tone: "failed", word: "Unhealthy" },
    ],
    [
      "one whose queue cider cannot read",
      { health: "unhealthy", unread_since: 1_762_300_000 },
      { tone: "failed", word: "Not answering" },
    ],
    ["one not read yet", { health: null }, { tone: "off", word: "Checking" }],
    [
      "one switched off while silent",
      { enabled: false, health: "unhealthy", unread_since: 1_762_300_000 },
      { tone: "off", word: "Disabled" },
    ],
  ] as const)("reads %s", (_case, client, expected) => {
    expect(word(clientChip({ ...answering, ...client }))).toEqual(expected);
  });
});

describe("sitOutChip", () => {
  it.each([
    ["rate_limited", { tone: "missing", word: "Slowed down" }],
    ["timed_out", { tone: "failed", word: "Benched" }],
    ["challenged", { tone: "missing", word: "Parked" }],
    ["auth_refused", { tone: "failed", word: "Login refused" }],
    ["unreachable", { tone: "failed", word: "Unreachable" }],
    ["malformed", { tone: "failed", word: "Unreadable" }],
    ["failed", { tone: "failed", word: "Unhealthy" }],
    ["blocked", { tone: "failed", word: "Not allowed" }],
  ] as const)("maps a run of %s", (cause, expected) => {
    expect(word(sitOutChip(cause))).toEqual(expected);
  });
});

describe("probeChip", () => {
  it.each([
    [
      { ok: true, message: "Connected." },
      { tone: "available", word: "Connected." },
    ],
    [
      { ok: false, message: "Connection failed.", detail: "timed out" },
      { tone: "failed", word: "Connection failed." },
    ],
    [
      { ok: false, cause: "slowed", message: "Slowed down by the site." },
      { tone: "missing", word: "Slowed down by the site." },
    ],
    [
      { ok: false, cause: "home-network", message: "Connection failed." },
      { tone: "failed", word: "Connection failed." },
    ],
  ] as const)("puts the probe's message on its tone", (result, expected) => {
    expect(word(probeChip(result))).toEqual(expected);
  });
});

describe("hardlinkChip", () => {
  it.each([
    ["linked", { tone: "available", word: "Hardlinks" }, "Hardlinks"],
    ["copies", { tone: "missing", word: "Imports copy" }, "Copies"],
    ["copies_accepted", { tone: "off", word: "Copies accepted" }, "Accepted"],
    ["untested", { tone: "off", word: "Not tested" }, "Not tested"],
  ] as const)("maps the served state %s, and its short word", (state, expected, short) => {
    expect([word(hardlinkChip(state)), hardlinkChip(state, { short: true }).word]).toEqual([
      expected,
      short,
    ]);
  });
});

describe("rootFolderChip", () => {
  const nowMs = Date.parse("2026-11-13T18:00:00");
  const folder = (states: HardlinkStateView[], accepted: number | null = null): RootFolderView => ({
    ...EMPTY_ROOT_FOLDER,
    id: 3,
    path: "/music",
    media_type: "music",
    created_at: 1_762_000_000,
    copies_accepted_at: accepted,
    hardlink: states.map((state, i) => ({
      client: `client ${i}`,
      state,
      downloads: "/downloads",
      reason: state === "untested" ? "permission denied" : null,
    })),
  });

  it("names the root by its worst check", () => {
    expect(
      [
        folder(["linked", "linked"]),
        folder(["linked", "copies", "untested"]),
        folder(["linked", "untested"]),
      ].map((root) => word(rootFolderChip(root, { nowMs }))),
    ).toEqual([
      { tone: "available", word: "Hardlinks" },
      { tone: "missing", word: "Imports copy" },
      { tone: "off", word: "Not tested" },
    ]);
  });

  it("dates accepted copies", () => {
    const accepted = Date.parse("2026-11-11T09:00:00") / 1000;
    expect(
      word(rootFolderChip(folder(["copies_accepted", "linked"], accepted), { nowMs })),
    ).toEqual({
      tone: "off",
      word: "Copies, accepted 11 Nov",
    });
  });

  it("leaves the acceptance day out of an undated chip", () => {
    const accepted = Date.parse("2026-11-11T09:00:00") / 1000;
    expect(
      word(rootFolderChip(folder(["copies_accepted"], accepted), { dated: false, nowMs })),
    ).toEqual({ tone: "off", word: "Copies accepted" });
  });

  it("says that a root is gone or closed to cider in place of how imports land", () => {
    expect(
      (["missing", "refused"] as const).map((state) =>
        word(rootFolderChip({ ...folder(["linked"]), state }, { nowMs })),
      ),
    ).toEqual([
      { tone: "failed", word: "Not found" },
      { tone: "failed", word: "No access" },
    ]);
  });

  it("has no chip before a check covers the root", () => {
    expect(rootFolderChip(folder([]), { nowMs })).toBeNull();
  });
});

describe("scanChip", () => {
  it.each([
    ["completed", { tone: "available", word: "Completed" }],
    ["running", { tone: "downloading", word: "Running" }],
    ["paused", { tone: "missing", word: "Paused" }],
    ["cancelled", { tone: "off", word: "Cancelled" }],
    ["failed", { tone: "failed", word: "Failed" }],
    ["idle", { tone: "off", word: "Not run yet" }],
  ] as const)("maps the scan state %s", (state, expected) => {
    expect(word(scanChip({ state, roots: [] }))).toEqual(expected);
  });

  it("throws on a state the server never serves", () => {
    expect(() => scanChip({ state: "stalled", roots: [] })).toThrow("unknown scan state: stalled");
  });

  const skipped = (
    phase: "not_found" | "no_access",
    path: string,
    seen: Pick<ScanRootView, "done" | "total"> = { done: 0, total: null },
  ): ScanRootView => ({ path, media_type: "movies", walk: { phase }, ...seen });

  it.each([
    [
      [skipped("not_found", "/movies")],
      "Folder not found",
      "/movies was not found, so it was not scanned.",
    ],
    [
      [skipped("no_access", "/movies")],
      "No access",
      "cider has no access to /movies, so it was not scanned.",
    ],
    [
      [skipped("no_access", "/movies"), skipped("no_access", "/tv")],
      "No access",
      "cider has no access to /movies and /tv, so they were not scanned.",
    ],
    [
      [skipped("no_access", "/movies"), skipped("not_found", "/tv")],
      "Folder not found",
      "/tv was not found, so it was not scanned. cider has no access to /movies, so it was not scanned.",
    ],
    [
      [skipped("not_found", "/movies", { done: 120, total: 1_340 })],
      "Folder not found",
      "/movies disappeared during the scan; 120 of 1,340 were scanned.",
    ],
    [
      [skipped("no_access", "/movies", { done: 1, total: 2 }), skipped("no_access", "/tv")],
      "No access",
      "cider has no access to /tv, so it was not scanned. cider lost access to /movies during the scan; 1 of 2 were scanned.",
    ],
  ])("reads a completed scan that passed over %j as %s, in red", (roots, chip, sentence) => {
    const ended = { state: "completed", roots };
    expect({ chip: word(scanChip(ended)), sentence: skippedFolders(ended) }).toEqual({
      chip: { tone: "failed", word: chip },
      sentence,
    });
  });

  it("keeps a running scan's own chip while it passes a folder over", () => {
    const running = { state: "running", roots: [skipped("not_found", "/movies")] };
    expect(word(scanChip(running))).toEqual({ tone: "downloading", word: "Running" });
    expect(skippedFolders(running)).toBeNull();
  });
});

describe("connectionChip", () => {
  const passed = { state: "probed", result: { ok: true, message: "Connection healthy." } } as const;
  const failed = { state: "probed", result: { ok: false, message: "Connection failed." } } as const;

  it.each([
    ["server", { state: "unset" }, { tone: "off", word: "Not connected" }],
    ["server", { state: "checking" }, { tone: "off", word: "Checking" }],
    ["server", passed, { tone: "available", word: "Connected" }],
    ["server", failed, { tone: "failed", word: "Can't connect" }],
    ["source", { state: "unset" }, { tone: "missing", word: "Not set up" }],
    ["source", { state: "checking" }, { tone: "off", word: "Checking" }],
    ["source", passed, { tone: "available", word: "Healthy" }],
    ["source", failed, { tone: "failed", word: "Failing" }],
  ] as const)("a %s %j reads %j", (kind, check, expected) => {
    expect(word(connectionChip(check, kind))).toEqual(expected);
  });
});

describe("the fixed chips", () => {
  it("names each with its tone", () => {
    const chips = [
      DISABLED,
      BLOCKLISTED,
      factChip("missing", "No indexer enabled"),
      CANT_EDIT,
      KEEPS_ITS_FILE,
      REFUSED,
    ];
    expect(chips.map(word)).toEqual([
      { tone: "off", word: "Disabled" },
      { tone: "failed", word: "Blocklisted" },
      { tone: "missing", word: "No indexer enabled" },
      { tone: "failed", word: "Can't edit" },
      { tone: "available", word: "Keeps its file" },
      { tone: "failed", word: "Refused" },
    ]);
  });
});

describe("requestLine", () => {
  const nowMs = Date.parse("2026-11-15T12:00:00");
  const daysAgo = (days: number) => new Date(nowMs - days * 86_400_000).toISOString();
  type Progress = NonNullable<AdminRequestView["progress"]>;
  const DECIDED_AT = Date.parse("2026-10-28T10:00:00") / 1000;
  const fullLineOf = (
    progress: Progress | null,
    {
      year = 2026,
      libraryId = 7,
      status = "approved",
    }: { year?: number; libraryId?: number | null; status?: AdminRequestView["status"] } = {},
  ) =>
    requestLine(
      {
        audience: "operator",
        request: { status, progress, year, library_id: libraryId, decided_at: DECIDED_AT },
      },
      nowMs,
    );
  const lineOf = (...args: Parameters<typeof fullLineOf>) => {
    const result = fullLineOf(...args);
    return result === null ? null : { ...word(result.status), condition: result.condition };
  };
  const episodes = (
    [ready, aired]: readonly [number, number],
    { next = null, download = null }: { next?: string | null; download?: number | null } = {},
  ): Progress => ({
    kind: "episodes",
    ...makeEpisodesReady(ready, aired, next),
    download_progress: download,
    complete_seasons: 2,
  });

  it("reads each approved condition as one word on its tone", () => {
    expect([
      lineOf({ kind: "downloading", progress: 0.624 }),
      lineOf({ kind: "waiting_for_release", release: "digital", on: "2026-12-03T00:00:00Z" }),
      lineOf({ kind: "waiting_for_release", release: null, on: null }),
      lineOf({ kind: "waiting_for_release", release: null, on: null }, { year: 2029 }),
      lineOf({ kind: "waiting_to_air", on: "2027-01-08T00:00:00Z" }),
      lineOf({ kind: "waiting_to_air", on: null }),
      lineOf({ kind: "in_cinemas", since: "2026-11-06T00:00:00Z" }),
    ]).toEqual([
      { tone: "downloading", word: "Downloading", condition: "downloading" },
      { tone: "upcoming", word: "Waiting", condition: "waiting_for_release" },
      { tone: "upcoming", word: "Waiting", condition: "release_undated" },
      { tone: "off", word: "Not released", condition: "not_released" },
      { tone: "upcoming", word: "Waiting", condition: "waiting_to_air" },
      { tone: "upcoming", word: "Waiting", condition: "waiting_to_air" },
      { tone: "upcoming", word: "In cinemas", condition: "in_cinemas" },
    ]);
  });

  it("reads an approved series by what is ready, its download ahead of it", () => {
    expect([
      lineOf(episodes([0, 9])),
      lineOf(episodes([8, 9])),
      lineOf(episodes([8, 9], { download: 0.62 })),
      lineOf(episodes([9, 9])),
    ]).toEqual([
      { tone: "off", word: "Searching", condition: "searching" },
      { tone: "missing", word: "Partly downloaded", condition: "partly_ready" },
      { tone: "downloading", word: "Downloading", condition: "downloading" },
      { tone: "available", word: "Available", condition: "available" },
    ]);
  });

  it("gives a bar only to a line that reports a download", () => {
    expect(
      [
        fullLineOf({ kind: "downloading", progress: 0.4 }),
        fullLineOf(episodes([8, 9], { download: 0.62 })),
        fullLineOf(episodes([8, 9])),
        fullLineOf(episodes([8, 9], { download: 0.62 }), { status: "completed" }),
      ].map((result) => result?.download),
    ).toEqual([0.4, 0.62, null, null]);
  });

  it("reads a completed series by what it holds, or what it still waits for", () => {
    const completed = (progress: Progress) => lineOf(progress, { status: "completed" });
    expect([
      completed(episodes([9, 9])),
      completed(episodes([1, 7])),
      completed(episodes([0, 7], { next: "2026-12-24T00:00:00Z" })),
      completed(episodes([0, 7])),
      completed({ kind: "gone" }),
    ]).toEqual([
      { tone: "available", word: "Available since 28 Oct · 2 seasons", condition: "available" },
      { tone: "available", word: "1 of 7 episodes ready", condition: "partly_ready" },
      { tone: "upcoming", word: "Waiting", condition: "waiting_to_air" },
      { tone: "off", word: "Searching", condition: "searching" },
      { tone: "off", word: "No longer in the library", condition: "gone" },
    ]);
  });

  it("names no release kind a movie waits for", () => {
    const waits = (["cinema", "physical", "digital_and_physical"] as const).map(
      (release) =>
        lineOf({ kind: "waiting_for_release", release, on: "2026-12-03T00:00:00Z" })?.word,
    );
    expect(waits).toEqual(["Waiting", "Waiting", "Waiting"]);
  });

  it("keeps the day a completed movie request became available", () => {
    expect(lineOf({ kind: "available", since: "2026-11-02T10:00:00Z" })).toEqual({
      tone: "available",
      word: "Available since 2 Nov",
      condition: "available",
    });
  });

  it("reads a search by how it ended: searching, grabbed, nothing found or failed", () => {
    const searched = (outcome: SearchResultView | null, at: string | null = daysAgo(2)) =>
      lineOf({ kind: "searching", last_search_at: at, outcome });
    expect([
      searched({ reason: "no_results" }),
      searched({ reason: "all_refused", candidates: 4 }),
      searched({ reason: "search_error" }, daysAgo(1)),
      searched({ reason: "grabbed", candidates: 3, release_title: "Movie.2026.1080p" }),
      searched(null, null),
      searched(null),
    ]).toEqual([
      { tone: "missing", word: "Nothing found", condition: "search_failed" },
      { tone: "missing", word: "Nothing found", condition: "search_failed" },
      { tone: "failed", word: "Failed", condition: "search_failed" },
      { tone: "downloading", word: "Grabbed", condition: "searching" },
      { tone: "off", word: "Searching", condition: "searching" },
      { tone: "off", word: "Searching", condition: "searching" },
    ]);
  });

  it("reads a search no source could answer as not searched", () => {
    expect(
      lineOf({
        kind: "searching",
        last_search_at: daysAgo(2),
        outcome: { reason: "sources_unavailable", sources: ["The Pirate Bay"] },
      }),
    ).toEqual({ tone: "missing", word: "Not searched", condition: "search_failed" });
  });

  it.each<[SearchResultView, string, string]>([
    [
      { reason: "all_identity_rejected", candidates: 2, sample_titles: [] },
      "missing",
      "Nothing found",
    ],
    [{ reason: "unconfirmed", candidates: 1 }, "missing", "Nothing found"],
    [{ reason: "all_blocklisted", candidates: 1 }, "missing", "Nothing found"],
    [{ reason: "all_judged", candidates: 1 }, "missing", "Nothing found"],
    [{ reason: "no_capable_client", candidates: 1 }, "missing", "Nothing found"],
    [{ reason: "availability_blocked" }, "missing", "Nothing found"],
    [{ reason: "grab_error", candidates: 1, release_title: "M" }, "failed", "Failed"],
    [
      { reason: "unwanted_mid_search", candidates: 1, release_title: "M" },
      "missing",
      "Nothing found",
    ],
    [{ reason: "unreached" }, "missing", "Nothing found"],
  ])("reads a search that ended %o as one word", (outcome, tone, expected) => {
    expect(lineOf({ kind: "searching", last_search_at: null, outcome })).toEqual({
      tone,
      word: expected,
      condition: "search_failed",
    });
  });

  it("says a title left the library, and shows nothing for an unread line", () => {
    expect([lineOf(null, { libraryId: null }), lineOf(null)]).toEqual([
      { tone: "missing", word: "Not in library", condition: "not_in_library" },
      null,
    ]);
  });
});

describe("requestLine for the requester", () => {
  const nowMs = Date.parse("2026-11-15T12:00:00");
  type Subject = Extract<Parameters<typeof requestLine>[0], { audience: "requester" }>["request"];
  const lineOf = (request: Subject) => {
    const result = requestLine({ audience: "requester", request }, nowMs);
    return result === null ? null : { ...word(result.status), condition: result.condition };
  };

  it("says a completed movie request is in the library since it arrived", () => {
    expect(
      lineOf({
        status: "completed",
        progress: { kind: "available", since: "2026-11-02T10:00:00Z" },
      }),
    ).toEqual({ tone: "available", word: "In library since 2 Nov", condition: "available" });
  });

  it("says a completed request's title is gone, and nothing while its line cannot be read", () => {
    expect([
      lineOf({ status: "completed", progress: { kind: "gone" } }),
      lineOf({ status: "completed", progress: null }),
    ]).toEqual([{ tone: "off", word: "No longer in the library", condition: "gone" }, null]);
  });

  it.each<{
    name: string;
    status: "approved" | "completed";
    ready: readonly [number, number];
    next?: string;
    download?: number;
    expected: { tone: string; word: string; detail: string | null; download: number | null };
  }>([
    {
      name: "leads with what is ready, then the next one",
      status: "approved",
      ready: [8, 9],
      next: "2026-12-25T00:00:00Z",
      expected: {
        tone: "available",
        word: "8 of 9 episodes ready",
        detail: "Next one Fri 25 Dec",
        download: null,
      },
    },
    {
      name: "puts a download under what is ready",
      status: "approved",
      ready: [8, 9],
      next: "2026-12-25T00:00:00Z",
      download: 0.62,
      expected: {
        tone: "available",
        word: "8 of 9 episodes ready",
        detail: "Downloading, 62%",
        download: 0.62,
      },
    },
    {
      name: "looks for a series with nothing ready",
      status: "approved",
      ready: [0, 9],
      next: "2026-12-25T00:00:00Z",
      expected: {
        tone: "off",
        word: "Looking for it",
        detail: "Next one Fri 25 Dec",
        download: null,
      },
    },
    {
      name: "counts a finished series the same way",
      status: "completed",
      ready: [9, 9],
      expected: { tone: "available", word: "9 episodes ready", detail: null, download: null },
    },
    {
      name: "waits for the next one of a finished series with nothing ready",
      status: "completed",
      ready: [0, 7],
      next: "2026-12-24T00:00:00Z",
      expected: { tone: "upcoming", word: "Next one Thu 24 Dec", detail: null, download: null },
    },
    {
      name: "looks for the undated season of a finished series with nothing ready",
      status: "completed",
      ready: [0, 7],
      expected: { tone: "off", word: "Looking for it", detail: null, download: null },
    },
  ])("$name", ({ status, ready, next = null, download = null, expected }) => {
    const result = requestLine(
      {
        audience: "requester",
        request: {
          status,
          progress: {
            kind: "episodes",
            ...makeEpisodesReady(ready[0], ready[1], next),
            download_progress: download,
          },
        },
      },
      nowMs,
    );
    expect({
      ...word(result?.status ?? null),
      detail: result?.detail,
      download: result?.download,
    }).toEqual(expected);
  });

  it("tells the requester no source was available for the last search", () => {
    expect(
      lineOf({
        status: "approved",
        progress: {
          kind: "searching",
          last_search_at: new Date(nowMs - 2 * 3_600_000).toISOString(),
          outcome: "sources_unavailable",
        },
      }),
    ).toEqual({
      tone: "missing",
      word: "No source available, searched 2 h ago",
      condition: "search_failed",
    });
  });

  it("words the requester's progress in sentences", () => {
    expect([
      lineOf({ status: "approved", progress: { kind: "downloading", progress: 0.62 } }),
      lineOf({
        status: "approved",
        year: 2026,
        progress: { kind: "waiting_for_release", release: "digital", on: "2026-12-03T00:00:00Z" },
      }),
      lineOf({
        status: "approved",
        year: 2026,
        progress: { kind: "waiting_for_release", release: null, on: null },
      }),
      lineOf({
        status: "approved",
        progress: {
          kind: "searching",
          last_search_at: new Date(nowMs - 2 * 86_400_000).toISOString(),
          outcome: "no_results",
        },
      }),
    ]).toEqual([
      { tone: "downloading", word: "Downloading, 62%", condition: "downloading" },
      {
        tone: "upcoming",
        word: "Waiting for digital release on 3 Dec",
        condition: "waiting_for_release",
      },
      { tone: "upcoming", word: "Waiting for release, no date yet", condition: "release_undated" },
      { tone: "missing", word: "Nothing found, searched 2 days ago", condition: "search_failed" },
    ]);
  });

  it("keeps a sentence for every kind of progress", () => {
    const approved = (progress: NonNullable<Subject["progress"]>, year = 2026) =>
      lineOf({ status: "approved", year, progress })?.word;
    const twoDaysAgo = new Date(nowMs - 2 * 86_400_000).toISOString();
    expect([
      approved({ kind: "waiting_for_release", release: "cinema", on: "2026-12-03T00:00:00Z" }),
      approved({ kind: "waiting_for_release", release: "physical", on: "2026-12-03T00:00:00Z" }),
      approved({
        kind: "waiting_for_release",
        release: "digital_and_physical",
        on: "2026-12-03T00:00:00Z",
      }),
      approved({ kind: "waiting_for_release", release: null, on: null }, 2029),
      approved({ kind: "waiting_to_air", on: "2027-01-08T00:00:00Z" }),
      approved({ kind: "waiting_to_air", on: null }),
      approved({ kind: "in_cinemas", since: "2026-11-06T00:00:00Z" }),
      approved({ kind: "searching", last_search_at: twoDaysAgo, outcome: "grabbed" }),
      approved({ kind: "searching", last_search_at: twoDaysAgo, outcome: "search_error" }),
      approved({ kind: "searching", last_search_at: twoDaysAgo, outcome: null }),
      approved({ kind: "searching", last_search_at: null, outcome: null }),
    ]).toEqual([
      "Waiting for cinema release on 3 Dec",
      "Waiting for physical release on 3 Dec",
      "Waiting for digital and physical release on 3 Dec",
      "Not released, expected 2029",
      "Starts Fri 8 Jan",
      "Waiting to air, no date yet",
      "In cinemas since 6 Nov",
      "Grabbed 2 days ago",
      "Search failed, searched 2 days ago",
      "Searched 2 days ago",
      "Not searched yet",
    ]);
  });

  it("reads a pending, a declined and an approved request with no progress", () => {
    expect([
      lineOf({ status: "pending", progress: null }),
      lineOf({ status: "declined", progress: null }),
      lineOf({ status: "approved", progress: null }),
    ]).toEqual([
      { tone: "upcoming", word: "Waiting for approval", condition: "pending" },
      { tone: "failed", word: "Declined", condition: "declined" },
      { tone: "upcoming", word: "Approved", condition: "approved" },
    ]);
  });
});
