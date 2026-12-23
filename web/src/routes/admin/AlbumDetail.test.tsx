import { describe, expect, it, vi } from "vitest";
import type { QueryClient } from "@tanstack/react-query";
import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Link, Route, Routes } from "react-router";
import { http, HttpResponse } from "msw";
import type { PathParams } from "msw";
import { Toaster } from "sonner";

import type {
  AcquisitionGate,
  AcquisitionStatusView,
  AlbumDetailView,
  SetAlbumMonitoredRequest,
  TrackView,
} from "@/lib/api";
import { formatDayMonth } from "@/lib/format";
import { headerActions, PLEX_LISTING, servePlexLink } from "@/test/plex";
import { server } from "@/test/server";
import { clientHoldingHome, renderWithProviders, staleHomeReads } from "@/test/render";
import {
  apiError,
  makeAcquisitionStatus,
  makeAlbumPageMockup,
  makeQueueItem,
  makeReleaseSearch,
  makeReleaseView,
  makeSearchMissingView as tally,
  makeTrackView,
} from "@/test/fixtures";
import { cellTexts, htmlElement, renderMusicInShell, stubDesktop, stubWidth } from "@/test/music";
import { Where } from "@/test/where";
import { AlbumDetail } from "@/routes/admin/AlbumDetail";

const NOW = new Date();
const MOCKUP = makeAlbumPageMockup(NOW);
const ALBUM = MOCKUP.detail.album;
const TITLE = ALBUM.title;

function serveAlbum({
  detail = MOCKUP.detail,
  acquisition = MOCKUP.acquisition,
}: { detail?: AlbumDetailView; acquisition?: AcquisitionStatusView } = {}) {
  const reads = { album: 0, files: 0, acquisition: 0 };
  const id = detail.album.id;
  server.use(
    http.get(`/api/albums/${id}`, () => {
      reads.album += 1;
      return HttpResponse.json(detail);
    }),
    http.get(`/api/albums/${id}/files`, () => {
      reads.files += 1;
      return HttpResponse.json(MOCKUP.files);
    }),
    http.get(`/api/albums/${id}/acquisition`, () => {
      reads.acquisition += 1;
      return HttpResponse.json(acquisition);
    }),
  );
  return reads;
}

function renderAlbum(queryClient?: QueryClient) {
  return renderWithProviders(
    <>
      <Routes>
        <Route path="/admin/albums/:id" element={<AlbumDetail />} />
        <Route path="/admin/artists/:id" element={<p>Artist page</p>} />
      </Routes>
      <Where />
      <Toaster />
    </>,
    [`/admin/albums/${ALBUM.id}`],
    queryClient === undefined ? {} : { queryClient },
  );
}

async function loaded() {
  return screen.findByRole("heading", { level: 1, name: TITLE });
}

describe("AlbumDetail header", () => {
  it("names the album, its type, year and artist, and says nothing of being monitored", async () => {
    stubDesktop();
    serveAlbum();
    renderAlbum();

    await loaded();
    const crumbs = screen.getAllByRole("link", { name: "The 2 Bears" });
    expect(crumbs.map((link) => link.getAttribute("href"))).toEqual([
      "/admin/artists/1",
      "/admin/artists/1",
    ]);
    expect(screen.getByText(/^Single · 2012/)).toHaveTextContent(/^Single · 2012 · The 2 Bears$/);
  });

  it.each([
    ["desktop", stubDesktop],
    ["phone", () => undefined],
  ])("says Not monitored after the artist on the %s", async (_layout, stubLayout) => {
    stubLayout();
    serveAlbum({ detail: { ...MOCKUP.detail, album: { ...ALBUM, monitored: false } } });
    renderAlbum();

    await loaded();
    expect(screen.getByText(/^Single · 2012/)).toHaveTextContent(
      /^Single · 2012 · The 2 Bears · Not monitored$/,
    );
  });

  it.each([
    ["desktop", stubDesktop],
    ["phone", () => undefined],
  ])("reads the album's state as one word on the %s", async (_layout, stubLayout) => {
    stubLayout();
    serveAlbum();
    renderAlbum();

    await loaded();
    const banner = screen.getByRole("banner");
    expect(within(banner).getByText("Missing")).toBeInTheDocument();
    expect(
      within(banner).queryByText(/track 1 is missing|track 1 missing/),
    ).not.toBeInTheDocument();
  });

  it.each([
    [{ state: "available" as const, have_track_count: 5 }, "Complete"],
    [{ state: "missing" as const }, "Missing"],
    [
      {
        state: "upcoming" as const,
        released_at: "2099-11-27T12:00:00Z",
        track_count: 0,
        have_track_count: 0,
      },
      "Upcoming",
    ],
    [{ state: "upcoming" as const, track_count: 0, have_track_count: 0 }, "No track list yet"],
    [{ state: "missing" as const, have_track_count: 0, monitored: false }, "Not in library"],
  ])("reads an album served %o as %s", async (album, word) => {
    stubDesktop();
    serveAlbum({ detail: { ...MOCKUP.detail, album: { ...ALBUM, ...album } } });
    renderAlbum();

    await loaded();
    expect(within(screen.getByRole("banner")).getByText(word)).toBeInTheDocument();
  });

  it("adds a running download's percent to its word", async () => {
    serveAlbum({ detail: { ...MOCKUP.detail, album: { ...ALBUM, state: "downloading" } } });
    const sockets: { send: (data: string) => void }[] = [];
    renderMusicInShell(`/admin/albums/${ALBUM.id}`, (client) => sockets.push(client));

    await loaded();
    await waitFor(() => expect(sockets).toHaveLength(1));
    const item = makeQueueItem({
      progress: 0.45,
      state: { kind: "downloading" },
      album_id: ALBUM.id,
    });
    act(() => sockets[0]?.send(JSON.stringify({ type: "queue.update", payload: [item] })));

    expect(
      await within(screen.getByRole("banner")).findByText("Downloading 45%"),
    ).toBeInTheDocument();
  });

  const HELD: readonly (readonly [string, AcquisitionGate[], RegExp])[] = [
    [
      "a backoff",
      [
        {
          kind: "failure_backoff",
          consecutive_failures: 3,
          last_failed_at: NOW.toISOString(),
          until: "2099-11-27T12:00:00Z",
        },
      ],
      /grabs failed in a row/,
    ],
    ["an open grab", [{ kind: "open_grab" }], /A grab is waiting/],
    ["a scheduled next search", [], /^Next search /],
  ];

  it.each(HELD)("shows no line under the state word for %s", async (_hold, gates, gone) => {
    stubDesktop();
    serveAlbum({ acquisition: { ...MOCKUP.acquisition, verdict: "waiting", gates } });
    renderAlbum();

    await loaded();
    await screen.findByText(/^Searched · /);
    const banner = screen.getByRole("banner");
    expect(within(banner).queryByText(gone)).not.toBeInTheDocument();
  });

  it("says the best quality is reached, under its state word", async () => {
    serveAlbum({
      detail: {
        ...MOCKUP.detail,
        album: {
          ...ALBUM,
          monitored: false,
          best_quality_reached: true,
          state: "available",
          have_track_count: ALBUM.track_count,
        },
      },
    });
    renderAlbum();

    await loaded();
    const banner = screen.getByRole("banner");
    expect(await within(banner).findByText("Best quality reached")).toBeInTheDocument();
    expect(within(banner).getByText("Complete")).toBeInTheDocument();
    expect(banner).not.toHaveTextContent("Not monitored");
  });

  it("reads an unmonitored album's served state, with nothing about searching", async () => {
    stubDesktop();
    serveAlbum({
      detail: { ...MOCKUP.detail, album: { ...ALBUM, monitored: false } },
      acquisition: { ...MOCKUP.acquisition, verdict: "not_monitored" },
    });
    renderAlbum();

    await loaded();
    await screen.findByText(/^Searched · /);
    const banner = screen.getByRole("banner");
    expect(banner).toHaveTextContent("Not monitored");
    expect(within(banner).getByText("Missing")).toBeInTheDocument();
    expect(within(banner).queryByText(/Next search/)).not.toBeInTheDocument();
  });

  it("keeps a failed read of the search status as an alert under the state word", async () => {
    serveAlbum();
    server.use(
      http.get(`/api/albums/${ALBUM.id}/acquisition`, () =>
        apiError(500, "internal", "database is locked"),
      ),
    );
    renderAlbum();

    await loaded();
    expect(await screen.findByRole("alert")).toHaveTextContent("database is locked");
    expect(within(screen.getByRole("banner")).getByText("Missing")).toBeInTheDocument();
  });
});

const TWO_DISCS: AlbumDetailView = {
  ...MOCKUP.detail,
  tracks: (
    [
      [1, 1, "Airbag", 316_000],
      [1, 2, "Lucky", null],
      [2, 1, "Polyethylene", 316_000],
    ] as const
  ).map(([disc_number, number, title, duration_ms], i) =>
    makeTrackView({
      id: 700 + i,
      disc_number,
      number,
      title,
      duration_ms,
      has_file: false,
      state: "missing",
    }),
  ),
};

describe("AlbumDetail tracks", () => {
  it("lists every track with its file state, time, format and size from lg", async () => {
    stubDesktop();
    serveAlbum();
    renderAlbum();

    await loaded();
    const table = await screen.findByRole("table");
    const [head, ...rows] = within(table).getAllByRole("row");
    expect(
      within(head ?? table)
        .getAllByRole("columnheader")
        .map((cell) => cell.textContent),
    ).toEqual(["#", "Title", "File", "Time", "Format", "Size", "Actions"]);
    expect(rows.map((row) => cellTexts(row))).toEqual([
      ["1", "Take a Look Around", "Missing", "5:16", "", "", ""],
      [
        "2",
        "Take a Look Around (The 2 Bears vs. House of House remix)",
        "Available",
        "6:55",
        "MP3-320",
        "16.8 MB",
        "",
      ],
      [
        "3",
        "Take a Look Around (The Wild Geese Swedger dub)",
        "Available",
        "7:10",
        "MP3-320",
        "17.5 MB",
        "",
      ],
      [
        "4",
        "Take a Look Around (The Wild Geese Totally Swedged Out)",
        "Available",
        "6:50",
        "MP3-320",
        "16.6 MB",
        "",
      ],
      ["5", "Take a Look Around (Caze Nove mix)", "Available", "6:40", "MP3-320", "16.2 MB", ""],
    ]);
    expect(screen.getByText("/music/The 2 Bears/Take a Look Around (Remixes) (2012)")).toHaveClass(
      "font-mono",
    );
  });

  it("numbers a multi-disc album per disc, under a row of its own from lg", async () => {
    stubDesktop();
    serveAlbum({ detail: TWO_DISCS });
    renderAlbum();

    await loaded();
    const [, ...rows] = within(await screen.findByRole("table")).getAllByRole("row");
    expect(rows.map((row) => cellTexts(row).slice(0, 2))).toEqual([
      ["Disc 1"],
      ["1", "Airbag"],
      ["2", "Lucky"],
      ["Disc 2"],
      ["1", "Polyethylene"],
    ]);
  });

  it("numbers a multi-disc album per disc, each disc a list of its own on the phone", async () => {
    serveAlbum({ detail: TWO_DISCS });
    renderAlbum();

    await loaded();
    const discs = [
      await screen.findByRole("list", { name: "Disc 1" }),
      screen.getByRole("list", { name: "Disc 2" }),
    ];
    expect(
      discs.map((disc) =>
        within(disc)
          .getAllByRole("listitem")
          .map((row) => row.textContent),
      ),
    ).toEqual([["1AirbagMissing · 5:16", "2LuckyMissing"], ["1PolyethyleneMissing · 5:16"]]);
    expect(
      screen.getAllByRole("heading", { level: 3 }).map((heading) => heading.textContent),
    ).toEqual(["Disc 1", "Disc 2"]);
  });

  it("leaves the time, format and size of a track without them empty", async () => {
    stubDesktop();
    serveAlbum({ detail: TWO_DISCS });
    renderAlbum();

    await loaded();
    const row = within(await screen.findByRole("table")).getByRole("row", { name: /Lucky/ });
    expect(cellTexts(row)).toEqual(["2", "Lucky", "Missing", "", "", "", ""]);
  });

  it("searches the album's releases from the missing track's row", async () => {
    stubDesktop();
    const user = userEvent.setup();
    serveAlbum();
    server.use(
      http.post(`/api/artists/1/albums/${ALBUM.id}/search`, () =>
        HttpResponse.json(makeReleaseSearch([])),
      ),
      http.get("/api/artists/1", () =>
        HttpResponse.json({ ...MOCKUP.detail, artist: { quality_profile_id: 1 } }),
      ),
      http.get("/api/quality-profiles", () => HttpResponse.json([])),
      http.get("/api/indexers", () => HttpResponse.json([])),
    );
    renderAlbum();

    await loaded();
    expect(await screen.findAllByRole("button", { name: /^Find releases: / })).toHaveLength(1);
    await user.click(
      await screen.findByRole("button", { name: "Find releases: Take a Look Around" }),
    );

    const dialog = await screen.findByRole("dialog", { name: "Releases" });
    expect(dialog).toHaveAccessibleDescription(`${TITLE} · ${MOCKUP.detail.artist_name}`);
  });

  it("Find releases opens a dialog named Releases over '<album> · <artist>', replacing nothing", async () => {
    stubDesktop();
    const user = userEvent.setup();
    serveAlbum();
    server.use(
      http.post(`/api/artists/1/albums/${ALBUM.id}/search`, () =>
        HttpResponse.json(makeReleaseSearch([makeReleaseView()])),
      ),
      http.get("/api/artists/1", () =>
        HttpResponse.json({ ...MOCKUP.detail, artist: { quality_profile_id: 1 } }),
      ),
      http.get("/api/quality-profiles", () => HttpResponse.json([])),
      http.get("/api/indexers", () => HttpResponse.json([])),
    );
    renderAlbum();

    await loaded();
    await user.click(screen.getByRole("button", { name: "Find releases" }));

    const dialog = await screen.findByRole("dialog", { name: "Releases" });
    expect(dialog).toHaveAccessibleDescription(`${TITLE} · ${MOCKUP.detail.artist_name}`);
    await within(dialog).findByText("1 release");
    expect(within(dialog).queryByText(/replace/)).toBeNull();
  });

  it("deletes one track's file from its row's menu", async () => {
    stubDesktop();
    const user = userEvent.setup();
    serveAlbum();
    renderAlbum();

    await loaded();
    await user.click(
      await screen.findByRole("button", {
        name: "Track actions: Take a Look Around (Caze Nove mix)",
      }),
    );
    await user.click(await screen.findByRole("menuitem", { name: "Delete file" }));

    const dialog = await screen.findByRole("dialog", { name: "Delete this file?" });
    expect(
      within(dialog).getByText("05 - Take a Look Around (Caze Nove mix).mp3"),
    ).toBeInTheDocument();
  });

  // Track 1 is missing, track 5 is the one deleted; the rest change per case.
  const withTracks = (changes: Record<number, Partial<TrackView>>): AlbumDetailView => ({
    ...MOCKUP.detail,
    tracks: MOCKUP.detail.tracks.map((track) => ({ ...track, ...changes[track.number] })),
  });
  const GONE = { has_file: false, state: "missing" } as const;

  it.each([
    [
      "the tracks it wants and lacks, never an optional one or the deleted one",
      withTracks({
        2: GONE,
        3: { has_file: false, state: "optional", edition_extra: "optional" },
      }),
      "Searches for one now, and for the album’s 2 missing tracks",
    ],
    [
      "nothing else once it lacks none",
      withTracks({ 1: { has_file: true, state: "available" } }),
      "Searches for one now",
    ],
  ])("getting another copy of a track searches for %s", async (_what, detail, words) => {
    stubDesktop();
    const user = userEvent.setup();
    serveAlbum({ detail });
    renderAlbum();

    await loaded();
    await user.click(
      await screen.findByRole("button", {
        name: "Track actions: Take a Look Around (Caze Nove mix)",
      }),
    );
    await user.click(await screen.findByRole("menuitem", { name: "Delete file" }));

    expect(
      await screen.findByRole("checkbox", { name: "Get another copy" }),
    ).toHaveAccessibleDescription(words);
  });

  it("offers no other copy of an optional track, and one of a track wanted again", async () => {
    stubDesktop();
    const user = userEvent.setup();
    serveAlbum({
      detail: withTracks({
        4: { edition_extra: "wanted" },
        5: { edition_extra: "optional" },
      }),
    });
    renderAlbum();
    await loaded();

    const offered: boolean[] = [];
    for (const title of ["The Wild Geese Totally Swedged Out", "Caze Nove mix"]) {
      await user.click(
        await screen.findByRole("button", {
          name: `Track actions: Take a Look Around (${title})`,
        }),
      );
      await user.click(await screen.findByRole("menuitem", { name: "Delete file" }));
      const dialog = await screen.findByRole("dialog", { name: "Delete this file?" });
      offered.push(within(dialog).queryByRole("checkbox", { name: "Get another copy" }) !== null);
      await user.click(within(dialog).getByRole("button", { name: "Cancel" }));
    }

    expect(offered).toEqual([true, false]);
  });

  it("offers to block a release for the song alone when the file was downloaded for it alone", async () => {
    stubDesktop();
    const user = userEvent.setup();
    serveAlbum();
    server.use(
      http.get(`/api/albums/${ALBUM.id}/files`, () =>
        HttpResponse.json(MOCKUP.files.map((file) => ({ ...file, grabbed_alone: true }))),
      ),
    );
    renderAlbum();

    await loaded();
    await user.click(
      await screen.findByRole("button", {
        name: "Track actions: Take a Look Around (Caze Nove mix)",
      }),
    );
    await user.click(await screen.findByRole("menuitem", { name: "Delete file" }));

    expect(
      await screen.findByRole("checkbox", { name: "Block this release for this song" }),
    ).not.toBeChecked();
  });

  it("marks Home and the calendar stale once a track's file delete went through", async () => {
    stubDesktop();
    const user = userEvent.setup();
    serveAlbum();
    server.use(
      http.delete(`/api/albums/${ALBUM.id}/files/:fileId`, () =>
        HttpResponse.json({ blocklisted: false, blocklist_unresolved: false }),
      ),
    );
    const queryClient = clientHoldingHome();
    renderAlbum(queryClient);

    await loaded();
    await user.click(
      await screen.findByRole("button", {
        name: "Track actions: Take a Look Around (Caze Nove mix)",
      }),
    );
    await user.click(await screen.findByRole("menuitem", { name: "Delete file" }));
    const dialog = await screen.findByRole("dialog", { name: "Delete this file?" });
    await user.click(within(dialog).getByRole("button", { name: "Delete file" }));

    await waitFor(() =>
      expect(staleHomeReads(queryClient)).toEqual({ home: true, calendar: true }),
    );
  });

  it("puts each track's state word in its colour on line 2 on the phone", async () => {
    serveAlbum();
    renderAlbum();

    await loaded();
    const rows = within(await screen.findByRole("list", { name: "Tracks" })).getAllByRole(
      "listitem",
    );
    expect(rows.map((row) => row.textContent)).toEqual([
      "1Take a Look AroundMissing · 5:16",
      "2Take a Look Around (The 2 Bears vs. House of House remix)Available · 6:55 · MP3-320 · 16.8 MB",
      "3Take a Look Around (The Wild Geese Swedger dub)Available · 7:10 · MP3-320 · 17.5 MB",
      "4Take a Look Around (The Wild Geese Totally Swedged Out)Available · 6:50 · MP3-320 · 16.6 MB",
      "5Take a Look Around (Caze Nove mix)Available · 6:40 · MP3-320 · 16.2 MB",
    ]);
    expect(within(rows[0] ?? document.body).getByText("Missing")).toHaveClass(
      "text-status-missing",
    );
    expect(screen.queryByRole("table")).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /^Find releases: / })).not.toBeInTheDocument();
  });

  it("shows a failed read of the files in the tracks band, with Retry", async () => {
    serveAlbum();
    server.use(
      http.get(`/api/albums/${ALBUM.id}/files`, () => apiError(500, "internal", "disk is gone")),
    );
    renderAlbum();

    await loaded();
    expect(await screen.findByText("disk is gone")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Retry" })).toBeInTheDocument();
  });
});

describe("AlbumDetail history", () => {
  it("says so when nothing has been searched, grabbed or imported yet", async () => {
    serveAlbum({
      detail: { ...MOCKUP.detail, history: [] },
      acquisition: makeAcquisitionStatus({ last_search_at: null, last_outcome: null }),
    });
    renderAlbum();

    await loaded();
    expect(
      await screen.findByText("Nothing has been searched, grabbed or imported for this album yet."),
    ).toBeInTheDocument();
  });

  it("lists the last search, then the album's served History lines", async () => {
    serveAlbum();
    renderAlbum();

    await loaded();
    const history = await screen.findByText("Searched · nothing found");
    const lines = within(history.closest("ul") ?? document.body).getAllByRole("listitem");
    expect(lines.map((line) => line.firstChild?.textContent)).toEqual([
      "Searched · nothing found",
      "Imported 4 tracks",
    ]);
  });
});

describe("AlbumDetail last search", () => {
  it("dates a search made by hand by its own end, not by the loop's last search", async () => {
    const loopSearched = new Date(NOW.getTime() - 4 * 86_400_000).toISOString();
    serveAlbum({
      acquisition: {
        ...MOCKUP.acquisition,
        last_search_at: loopSearched,
        last_outcome: {
          since: new Date(NOW.getTime() - 3_600_000).toISOString(),
          season_pack: false,
          result: { reason: "no_results" },
        },
      },
    });
    renderAlbum();

    await loaded();
    const line = htmlElement((await screen.findByText("Searched · nothing found")).closest("li"));
    expect(line).not.toHaveTextContent(formatDayMonth(loopSearched));
  });

  it.each([
    ["desktop", 1440],
    ["phone", 390],
  ])("opens the releases a search found and took none of, on the %s", async (_layout, width) => {
    stubWidth(width);
    const user = userEvent.setup();
    serveAlbum({
      acquisition: {
        ...MOCKUP.acquisition,
        last_outcome: {
          since: MOCKUP.acquisition.last_search_at ?? "",
          season_pack: false,
          result: { reason: "all_refused", candidates: 429 },
        },
      },
    });
    server.use(
      http.post(`/api/artists/1/albums/${ALBUM.id}/search`, () =>
        HttpResponse.json(makeReleaseSearch([makeReleaseView()])),
      ),
      http.get("/api/artists/1", () =>
        HttpResponse.json({ ...MOCKUP.detail, artist: { quality_profile_id: 1 } }),
      ),
      http.get("/api/quality-profiles", () => HttpResponse.json([])),
      http.get("/api/indexers", () => HttpResponse.json([])),
    );
    renderAlbum();

    await loaded();
    await user.click(
      await screen.findByRole("button", { name: /^Searched · 429 releases, none accepted/ }),
    );

    const dialog = await screen.findByRole("dialog", { name: "Releases" });
    expect(dialog).toHaveAccessibleDescription(`${TITLE} · ${MOCKUP.detail.artist_name}`);
    await within(dialog).findByText("1 release");
  });

  it("leaves a search that found nothing as text", async () => {
    serveAlbum();
    renderAlbum();

    await loaded();
    await screen.findByText("Searched · nothing found");
    expect(screen.queryByRole("button", { name: /^Searched/ })).toBeNull();
  });
});

const RELEASE_GROUP = "b1392450-e666-3926-a536-22c65f834433";

const UNWATCHED: AlbumDetailView = {
  ...MOCKUP.detail,
  album: {
    ...ALBUM,
    mb_id: RELEASE_GROUP,
    monitored: false,
    state: "upcoming",
    track_count: 0,
    have_track_count: 0,
  },
  tracks: [],
  history: [],
};

function rowNames(): (string | null)[] {
  const row = screen.getByRole("button", { name: "More album actions" }).parentElement;
  return within(row ?? document.body)
    .getAllByRole("button")
    .map((button) => button.getAttribute("aria-label") ?? button.textContent);
}

async function menuLines(user: ReturnType<typeof userEvent.setup>): Promise<(string | null)[]> {
  await user.click(screen.getByRole("button", { name: "More album actions" }));
  return within(await screen.findByRole("menu"))
    .getAllByRole("menuitem")
    .map((item) => item.textContent);
}

describe("AlbumDetail actions", () => {
  it("runs Search missing for the album and confirms it in a toast", async () => {
    stubDesktop();
    const user = userEvent.setup();
    serveAlbum();
    server.use(
      http.post(`/api/albums/${ALBUM.id}/search-missing`, () =>
        HttpResponse.json(tally({ grabbed: 1 })),
      ),
    );
    renderAlbum();

    await loaded();
    await user.click(screen.getByRole("button", { name: "Search missing" }));

    expect(await screen.findByText(`Downloading “${TITLE}”`)).toBeInTheDocument();
  });

  it("gets an album not watched, naming it, and re-reads it", async () => {
    const user = userEvent.setup();
    const reads = serveAlbum({ detail: UNWATCHED });
    const sent: unknown[] = [];
    server.use(
      http.post("/api/artists/1/albums", async ({ request }) => {
        sent.push(await request.json());
        return HttpResponse.json({ ...UNWATCHED.album, monitored: true });
      }),
    );
    renderAlbum();

    await loaded();
    await user.click(screen.getByRole("button", { name: "Get album" }));

    expect(await screen.findByText(`Added “${TITLE}”, searching now`)).toBeInTheDocument();
    expect(sent).toEqual([{ release_group_mb_id: RELEASE_GROUP }]);
    await waitFor(() => expect(reads.album).toBe(2));
  });

  it("asks for the missing tracks of an album partly held", async () => {
    const user = userEvent.setup();
    const album = { ...ALBUM, mb_id: RELEASE_GROUP, monitored: false };
    serveAlbum({ detail: { ...MOCKUP.detail, album } });
    server.use(
      http.post("/api/artists/1/albums", () => HttpResponse.json({ ...album, monitored: true })),
    );
    renderAlbum();

    await loaded();
    await user.click(screen.getByRole("button", { name: "Get missing tracks" }));

    expect(await screen.findByText(`Added “${TITLE}”, searching now`)).toBeInTheDocument();
  });

  it("shows a failed Get album under the header", async () => {
    const user = userEvent.setup();
    serveAlbum({ detail: UNWATCHED });
    server.use(http.post("/api/artists/1/albums", () => HttpResponse.error()));
    renderAlbum();

    await loaded();
    await user.click(screen.getByRole("button", { name: "Get album" }));

    expect(await screen.findByRole("alert")).toHaveTextContent("Couldn't get the album.");
  });

  const COMPLETE: AlbumDetailView = {
    ...MOCKUP.detail,
    album: { ...ALBUM, state: "available", have_track_count: ALBUM.track_count },
  };
  const PARTLY_HELD: AlbumDetailView = {
    ...MOCKUP.detail,
    album: { ...ALBUM, mb_id: RELEASE_GROUP, monitored: false },
  };
  // The served shape of an album whose every track is off the standard edition.
  const ALL_OPTIONAL: AlbumDetailView = {
    ...MOCKUP.detail,
    album: {
      ...ALBUM,
      mb_id: RELEASE_GROUP,
      monitored: false,
      state: "available",
      track_count: 6,
      have_track_count: 2,
    },
  };
  const ALWAYS = ["Refresh & scan", "Delete album"];

  it.each([
    [
      "watched and missing",
      MOCKUP.detail,
      ["Search missing", "Find releases", "Manual import", "Monitored"],
    ],
    ["not watched", UNWATCHED, ["Get album", "Find releases", "Manual import"]],
    [
      "held in part",
      PARTLY_HELD,
      ["Get missing tracks", "Find releases", "Manual import", "Monitor"],
    ],
    ["complete", COMPLETE, ["Find releases", "Manual import", "Monitored"]],
    ["of optional tracks alone", ALL_OPTIONAL, ["Find releases", "Manual import", "Monitor"]],
  ])("draws the desktop row and menu of an album %s", async (_, detail, buttons) => {
    stubDesktop();
    const user = userEvent.setup();
    serveAlbum({ detail });
    renderAlbum();

    await loaded();
    expect(rowNames()).toEqual([...buttons, "More album actions"]);
    expect(await menuLines(user)).toEqual(ALWAYS);
  });

  it.each([
    [
      "watched and missing",
      MOCKUP.detail,
      "Search missing",
      ["Find releases", "Stop monitoring", ...ALWAYS],
    ],
    ["not watched", UNWATCHED, "Get album", ["Find releases", ...ALWAYS]],
    ["held in part", PARTLY_HELD, "Get missing tracks", ["Find releases", "Monitor", ...ALWAYS]],
    ["complete", COMPLETE, "Find releases", ["Stop monitoring", ...ALWAYS]],
    ["of optional tracks alone", ALL_OPTIONAL, "Find releases", ["Monitor", ...ALWAYS]],
  ])("draws the phone row and menu of an album %s", async (_, detail, worded, menu) => {
    const user = userEvent.setup();
    serveAlbum({ detail });
    renderAlbum();

    await loaded();
    expect(rowNames()).toEqual([worded, "Manual import", "More album actions"]);
    expect(screen.getByRole("button", { name: worded })).toHaveClass("h-11", "flex-1");
    expect(screen.getByRole("button", { name: "Manual import" })).toHaveClass("size-11");
    expect(await menuLines(user)).toEqual(menu);
  });

  it("shows a failed search under the header, not in a toast", async () => {
    stubDesktop();
    const user = userEvent.setup();
    serveAlbum();
    server.use(
      http.post(`/api/albums/${ALBUM.id}/search-missing`, () =>
        HttpResponse.json(tally({ errored: 1 })),
      ),
    );
    renderAlbum();

    await loaded();
    await user.click(screen.getByRole("button", { name: "Search missing" }));

    expect(await screen.findByRole("alert")).toHaveTextContent("The search failed.");
    expect(screen.queryByText(`Nothing found for “${TITLE}”`)).not.toBeInTheDocument();
  });

  it("does not show one album's failed search under another album's header", async () => {
    stubDesktop();
    const user = userEvent.setup();
    const other: AlbumDetailView = {
      ...MOCKUP.detail,
      album: { ...ALBUM, id: ALBUM.id + 100, title: "Another Album" },
    };
    serveAlbum();
    serveAlbum({ detail: other });
    server.use(
      http.post(`/api/albums/${ALBUM.id}/search-missing`, () =>
        HttpResponse.json(tally({ errored: 1 })),
      ),
    );
    renderWithProviders(
      <>
        <Routes>
          <Route path="/admin/albums/:id" element={<AlbumDetail />} />
        </Routes>
        <Link to={`/admin/albums/${ALBUM.id}`}>go A</Link>
        <Link to={`/admin/albums/${other.album.id}`}>go B</Link>
      </>,
      [`/admin/albums/${other.album.id}`],
    );
    await screen.findByRole("heading", { level: 1, name: "Another Album" });
    await user.click(screen.getByRole("link", { name: "go A" }));
    await loaded();
    await user.click(screen.getByRole("button", { name: "Search missing" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("The search failed.");

    await user.click(screen.getByRole("link", { name: "go B" }));

    await screen.findByRole("heading", { level: 1, name: "Another Album" });
    expect(screen.queryByText("The search failed.")).not.toBeInTheDocument();
  });

  it("switches monitoring off from the Monitored button", async () => {
    stubDesktop();
    const user = userEvent.setup();
    serveAlbum();
    const sent: SetAlbumMonitoredRequest[] = [];
    server.use(
      http.patch<PathParams, SetAlbumMonitoredRequest>(
        `/api/artists/1/albums/${ALBUM.id}`,
        async ({ request }) => {
          sent.push(await request.json());
          return HttpResponse.json({ ...ALBUM, monitored: false });
        },
      ),
    );
    renderAlbum();

    await loaded();
    const monitored = screen.getByRole("button", { name: "Monitored" });
    expect(monitored).toHaveAttribute("aria-pressed", "true");
    await user.click(monitored);

    await waitFor(() => expect(sent).toEqual([{ monitored: false }]));
  });

  it("opens the manual import at the album's downloads", async () => {
    stubDesktop();
    const user = userEvent.setup();
    serveAlbum();
    server.use(http.get(`/api/albums/${ALBUM.id}/manual-import`, () => HttpResponse.json([])));
    renderAlbum();

    await loaded();
    await user.click(screen.getByRole("button", { name: "Manual import" }));

    expect(await screen.findByRole("dialog")).toBeInTheDocument();
  });

  it("deletes the album from its menu and returns to the artist", async () => {
    stubDesktop();
    const user = userEvent.setup();
    serveAlbum();
    server.use(
      http.delete(`/api/albums/${ALBUM.id}`, () => new HttpResponse(null, { status: 204 })),
    );
    renderAlbum();

    await loaded();
    await user.click(screen.getByRole("button", { name: "More album actions" }));
    await user.click(await screen.findByRole("menuitem", { name: "Delete album" }));
    const dialog = await screen.findByRole("dialog", { name: `Delete ${TITLE}?` });
    await user.click(within(dialog).getByRole("button", { name: "Delete album" }));

    expect(await screen.findByText("Artist page")).toBeInTheDocument();
  });
});

describe("AlbumDetail live refresh", () => {
  it("makes no request on a timer, and re-reads when a music frame says the library changed", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    let socket: { send: (data: string) => void } | null = null;
    const reads = serveAlbum();
    renderMusicInShell(`/admin/albums/${ALBUM.id}`, (client) => {
      socket = client;
    });

    await loaded();
    await waitFor(() => expect(reads).toEqual({ album: 1, files: 1, acquisition: 1 }));
    await act(() => vi.advanceTimersByTimeAsync(15_000));
    expect(reads).toEqual({ album: 1, files: 1, acquisition: 1 });

    await waitFor(() => expect(socket).not.toBeNull());
    act(() =>
      socket?.send(
        JSON.stringify({
          type: "library.update",
          payload: { media_type: "music", action: "changed", id: 1 },
        }),
      ),
    );
    await waitFor(() => expect(reads).toEqual({ album: 2, files: 2, acquisition: 2 }));
  });
});

describe("old album links", () => {
  it.each([[`/admin/artists/1?album=${ALBUM.id}`], [`/admin/albums/${ALBUM.id}`]])(
    "open the album page from %s",
    async (entry) => {
      serveAlbum();
      renderMusicInShell(entry);

      expect(await loaded()).toBeInTheDocument();
    },
  );
});

describe("AlbumDetail Listen in Plex", () => {
  const PATH = `/api/albums/${ALBUM.id}`;

  it.each([
    {
      name: "a main button on the desktop",
      desktop: true,
      row: [
        "Search missing",
        "Listen in Plex",
        "Find releases",
        "Manual import",
        "Monitored",
        "More album actions",
      ],
    },
    {
      name: "a main button on the phone",
      row: ["Search missing", "Listen in Plex", "Manual import", "More album actions"],
    },
    {
      name: "no main button on the phone",
      album: { state: "available" as const, have_track_count: 5 },
      row: ["Find releases", "Listen in Plex", "Manual import", "More album actions"],
    },
  ])("stands before Manual import, and from lg before Find releases, with $name", async (page) => {
    if (page.desktop) {
      stubDesktop();
    }
    serveAlbum({ detail: { ...MOCKUP.detail, album: { ...ALBUM, ...page.album } } });
    servePlexLink(PATH, PLEX_LISTING);
    renderAlbum();

    await screen.findByRole("link", { name: "Listen in Plex" });
    expect(headerActions()).toEqual(page.row);
  });

  it("asks Plex nothing for an album with no track on disk", async () => {
    const plex = servePlexLink(PATH, PLEX_LISTING);
    serveAlbum({ detail: { ...MOCKUP.detail, album: { ...ALBUM, have_track_count: 0 } } });
    renderAlbum();

    await loaded();
    await screen.findByText("Missing");
    expect(plex.asked).toBe(0);
  });
});
