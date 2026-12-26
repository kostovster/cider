import { afterEach, describe, expect, it, vi } from "vitest";
import type { QueryClient } from "@tanstack/react-query";
import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Route, Routes } from "react-router";
import { Toaster } from "sonner";
import { http, HttpResponse } from "msw";

import type {
  EpisodeFileView,
  EpisodeHistoryView,
  EpisodeView,
  QueueItemView,
  SeriesDetailView,
  SeriesView,
} from "@/lib/api";
import { server } from "@/test/server";
import { clientHoldingHome, renderWithProviders, staleHomeReads } from "@/test/render";
import {
  QUALITY_PROFILE,
  apiError,
  makeEpisodeView,
  makeReleaseSearch,
  makeReleaseView,
  makeSeasonDetailView,
  makeSeriesDetailView,
  makeSeriesView,
} from "@/test/fixtures";
import { makeMobLandMockup } from "@/test/mockups/series";
import { renderMusicInShell, stubDesktop } from "@/test/music";
import { layOutText } from "@/test/text-layout";
import { BrowserBack } from "@/test/where";
import { SeriesDetail } from "@/routes/admin/SeriesDetail";

const MOBLAND = makeMobLandMockup(new Date());
const OWNED = { count: 4, size_bytes: 9_900_000_000 };

function serveSeries({
  detail = MOBLAND.detail,
  episodes = MOBLAND.episodes,
  history = MOBLAND.history,
  files = MOBLAND.files,
  owned = OWNED,
}: {
  detail?: SeriesDetailView;
  episodes?: EpisodeView[];
  history?: EpisodeHistoryView[];
  files?: EpisodeFileView[];
  owned?: { count: number; size_bytes: number };
} = {}): { history: number; ownedFiles: number } {
  const calls = { history: 0, ownedFiles: 0 };
  server.use(
    http.get("/api/series/1", () => HttpResponse.json(detail)),
    http.get("/api/series/1/episodes", () => HttpResponse.json(episodes)),
    http.get("/api/series/1/history", () => {
      calls.history += 1;
      return HttpResponse.json(history);
    }),
    http.get("/api/series/1/owned-files", () => {
      calls.ownedFiles += 1;
      return HttpResponse.json(owned);
    }),
    http.get("/api/quality-profiles", () => HttpResponse.json([QUALITY_PROFILE])),
    http.get("/api/series/1/episodes/:episodeId/files", ({ params }) =>
      HttpResponse.json(
        files.filter((file) => file.episode_ids.includes(Number(params.episodeId))),
      ),
    ),
  );
  return calls;
}

function serveMissing() {
  serveSeries({
    detail: makeSeriesDetailView({
      series: makeSeriesView({ missing_episodes: 2 }),
      seasons: [makeSeasonDetailView({ id: 1, number: 1 })],
    }),
    episodes: [1, 2].map((n) =>
      makeEpisodeView({ id: n, number: n, season_id: 1, state: "missing", monitored: true }),
    ),
    history: [],
    owned: { count: 0, size_bytes: 0 },
  });
}

async function openWithDownloadAt40() {
  const queue: QueueItemView[] = [
    {
      id: "h",
      name: "Episode",
      client: "qbit",
      category: "tv",
      progress: 0.4,
      state: { kind: "downloading" },
      size_bytes: 100,
      downloaded_bytes: 40,
      speed_bytes_per_sec: 0,
      save_path: "/data",
      series_id: 1,
    },
  ];
  const sockets: { send: (data: string) => void }[] = [];
  renderMusicInShell("/admin/series/1", (client) => sockets.push(client));
  await waitFor(() => expect(sockets).toHaveLength(1));
  act(() => sockets[0]?.send(JSON.stringify({ type: "queue.update", payload: queue })));
}

function renderAtRoute(path = "/admin/series/1", queryClient?: QueryClient) {
  return renderWithProviders(
    <>
      <Routes>
        <Route path="/admin/series/:id" element={<SeriesDetail />} />
        <Route path="/admin/series" element={<div>Series list page</div>} />
      </Routes>
      <Toaster />
    </>,
    [path],
    queryClient === undefined ? {} : { queryClient },
  );
}

function episodeRow(code: string): HTMLElement {
  const row = screen.getByRole("switch", { name: `Monitor ${code}` }).closest("li");
  if (!(row instanceof HTMLElement)) {
    throw new Error(`no row for ${code}`);
  }
  return row;
}

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe("Series page", () => {
  it.each(["phone", "desktop"] as const)(
    "says what is on disk, then what airs and is missing, on the %s",
    async (width) => {
      if (width === "desktop") {
        stubDesktop();
      }
      serveSeries();
      renderAtRoute();

      expect(await screen.findByRole("heading", { level: 1, name: "MobLand" })).toBeInTheDocument();
      const held = await screen.findByText("4 of 20 episodes · 9.9 GB");
      const missing = await screen.findByText("3 episodes of Season 1 missing");
      expect(missing).toHaveClass("text-status-missing");
      expect(missing.parentElement).toHaveTextContent(
        /^S2E9 airs \w{3} \d{1,2} \w{3} · 3 episodes of Season 1 missing$/,
      );
      expect(held.compareDocumentPosition(missing) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
      expect(
        await screen.findByText(
          width === "desktop"
            ? "2025 · Paramount+ · Continuing · HD English"
            : "2025 · Paramount+ · HD English",
        ),
      ).toBeInTheDocument();
      expect(screen.getByRole("link", { name: "Series" })).toHaveAttribute("href", "/admin/series");
    },
  );

  it.each([
    { held: 40, total: 40, bytes: 28_200_000_000, words: "Complete · 28.2 GB" },
    { held: 1, total: 39, bytes: 859_000_000, words: "1 of 39 episodes · 859 MB" },
    { held: 0, total: 24, bytes: 0, words: "0 of 24 episodes" },
    { held: 0, total: 0, bytes: 0, words: "No episodes yet" },
  ])("says $words of a series holding $held of $total", async ({ held, total, bytes, words }) => {
    serveSeries({
      detail: makeSeriesDetailView({
        series: makeSeriesView({
          title: "Tulsa King",
          downloaded_episodes: held,
          total_episodes: total,
        }),
        seasons: [],
      }),
      episodes: [],
      history: [],
      owned: { count: held, size_bytes: bytes },
    });
    renderAtRoute();

    const line = await screen.findByText(words);
    const banner = screen.getByRole("banner");
    expect(within(banner).queryByText(/missing|airs|announced|Downloading/)).toBeNull();
    expect(banner).toContainElement(line);
  });

  it.each([
    {
      name: "an announced season with nothing dated",
      series: { announced_season: 5 },
      line: "Season 5 announced, no date yet",
    },
    {
      name: "the dated episode over an announced season",
      series: {
        announced_season: 5,
        next_airing: { at: "2099-11-13T12:00:00Z", season_number: 4, episode_number: 1 },
      },
      line: /^S4E1 airs /,
    },
  ])("names $name", async ({ series, line }) => {
    serveSeries({
      detail: makeSeriesDetailView({ series: makeSeriesView(series), seasons: [] }),
      episodes: [],
      history: [],
    });
    renderAtRoute();

    const coming = await screen.findByText(line);
    expect(within(screen.getByRole("banner")).getByText(/announced|airs/)).toBe(coming);
  });

  it("says Not monitored in the muted line of facts", async () => {
    serveSeries({
      detail: makeSeriesDetailView({ series: makeSeriesView({ monitored: false }), seasons: [] }),
      episodes: [],
      history: [],
    });
    renderAtRoute();

    expect(
      await screen.findByText("2022 · Apple TV+ · HD English · Not monitored"),
    ).toBeInTheDocument();
  });

  it("ends what is to come with the running download", async () => {
    serveMissing();
    await openWithDownloadAt40();

    const missing = await screen.findByText("2 episodes of Season 1 missing");
    await waitFor(() =>
      expect(missing.parentElement).toHaveTextContent(
        /^2 episodes of Season 1 missing · Downloading 40%$/,
      ),
    );
  });

  it.each([
    {
      mix: "one missing in Season 1 and one downloading in Season 2",
      states: ["missing", "downloading"],
      served: 1,
      sentence: "1 episode of Season 1 missing",
      wanted: ["1 wanted"],
    },
    {
      mix: "every missing episode downloading",
      states: ["downloading", "downloading"],
      served: 0,
      sentence: null,
      wanted: [],
    },
  ] as const)(
    "counts only what nothing is downloading, with $mix",
    async ({ states, served, sentence, wanted }) => {
      stubDesktop();
      const seasons = [1, 2].map((n) => makeSeasonDetailView({ id: n, number: n }));
      serveSeries({
        detail: makeSeriesDetailView({
          series: makeSeriesView({ missing_episodes: served, next_airing: null }),
          seasons,
        }),
        episodes: states.map((state, i) =>
          makeEpisodeView({ id: i + 1, number: 1, season_id: i + 1, state }),
        ),
        history: [],
      });
      renderAtRoute();

      await screen.findByRole("switch", { name: "Monitor season 1" });
      expect(screen.queryByText(/^\d.* missing$/)?.textContent ?? null).toBe(sentence);
      expect(screen.queryAllByText(/^\d+ wanted$/).map((node) => node.textContent)).toEqual(wanted);
    },
  );

  it.each([
    { width: "phone", missing: 3, row: ["Search missing", "Find releases"] },
    { width: "phone", missing: 0, row: ["Find releases"] },
    { width: "desktop", missing: 3, row: ["Search missing", "Find releases"] },
    { width: "desktop", missing: 0, row: ["Find releases"] },
  ])(
    "draws Search missing only while episodes are missing, beside one menu: $width, $missing missing",
    async ({ width, missing, row }) => {
      if (width === "desktop") {
        stubDesktop();
      }
      const { detail } = MOBLAND;
      serveSeries({
        detail: { ...detail, series: { ...detail.series, missing_episodes: missing } },
      });
      renderAtRoute();

      await screen.findByRole("heading", { level: 1, name: "MobLand" });
      const header = within(screen.getByRole("banner"));
      expect(
        header
          .getAllByRole("button")
          .map((button) => button.getAttribute("aria-label") ?? button.textContent),
      ).toEqual(["More actions", ...row]);
      await userEvent.click(header.getByRole("button", { name: "More actions" }));
      expect((await screen.findAllByRole("menuitem")).map((item) => item.textContent)).toEqual([
        "Refresh metadata",
        "Release names",
        "Delete series",
      ]);
    },
  );

  it("says what the series is about in its header, More opening a long text", async () => {
    layOutText(300);
    const overview = "Two mob families clash in London. ".repeat(10).trim();
    const { detail } = MOBLAND;
    serveSeries({ detail: { ...detail, series: { ...detail.series, overview } } });
    renderAtRoute();

    await screen.findByRole("heading", { level: 1, name: "MobLand" });
    const about = within(within(screen.getByRole("banner")).getByRole("region", { name: "About" }));
    expect(about.getByText(overview)).toBeInTheDocument();
    await userEvent.click(about.getByRole("button", { name: "More" }));
    expect(about.getByRole("button", { name: "Less" })).toBeInTheDocument();
  });

  it("draws no description of a series without one", async () => {
    serveSeries();
    renderAtRoute();

    await screen.findByRole("heading", { level: 1, name: "MobLand" });
    expect(screen.queryByRole("region", { name: "About" })).toBeNull();
  });

  it.each([
    {
      name: "the season airing next",
      series: { next_airing: { at: "2099-01-01T12:00:00Z", season_number: 2, episode_number: 9 } },
      wanted: [3],
      filed: [1],
      path: "/admin/series/1",
      open: "Season 2",
    },
    {
      name: "else the newest with a missing episode",
      series: {},
      wanted: [1, 2],
      filed: [3],
      path: "/admin/series/1",
      open: "Season 2",
    },
    {
      name: "else the newest with a file",
      series: {},
      wanted: [],
      filed: [1, 2],
      path: "/admin/series/1",
      open: "Season 2",
    },
    {
      name: "else the newest",
      series: {},
      wanted: [],
      filed: [],
      path: "/admin/series/1",
      open: "Season 4",
    },
    {
      name: "a linked episode's season before any",
      series: { next_airing: { at: "2099-01-01T12:00:00Z", season_number: 2, episode_number: 9 } },
      wanted: [3],
      filed: [2],
      path: "/admin/series/1?episode=1",
      open: "Season 1",
    },
  ])("opens $name", async ({ series, wanted, filed, path, open }) => {
    const numbers = [1, 2, 3, 4];
    serveSeries({
      detail: makeSeriesDetailView({
        series: makeSeriesView(series),
        seasons: numbers.map((number) =>
          makeSeasonDetailView({
            id: number,
            number,
            downloaded_episodes: filed.includes(number) ? 1 : 0,
          }),
        ),
      }),
      episodes: numbers.map((number) =>
        makeEpisodeView({
          id: number,
          season_id: number,
          monitored: wanted.includes(number),
          has_file: filed.includes(number),
          state: filed.includes(number) ? "available" : "missing",
        }),
      ),
      history: [],
    });
    renderAtRoute(path);

    await screen.findByRole("switch", { name: "Monitor season 1" });
    expect(
      screen
        .getAllByRole("button", { name: /, collapse$/ })
        .map((button) => button.getAttribute("aria-label")),
    ).toEqual([`${open}, collapse`]);
  });

  it("draws every season as a section, newest first, the ones not opened collapsed", async () => {
    stubDesktop();
    serveSeries();
    renderAtRoute();

    const two = await screen.findByRole("button", { name: "Season 2, collapse" });
    const one = screen.getByRole("button", { name: "Season 1, expand" });
    expect(two.compareDocumentPosition(one) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(within(two).getByText("4 of 10 with files · 4 deleted · 2 to come")).toBeInTheDocument();
    expect(screen.getAllByText("Monitor")).toHaveLength(2);
    expect(screen.getByText("Nervous Breakdown")).toBeInTheDocument();
    expect(screen.queryByRole("list", { name: "Season 1" })).toBeNull();

    await userEvent.click(one);
    expect(await screen.findByRole("list", { name: "Season 1" })).toBeInTheDocument();
  });

  it("says a season falls back to a pack, with Find season pack opening its packs", async () => {
    stubDesktop();
    serveSeries();
    let searched = "";
    server.use(
      http.get("/api/indexers", () => HttpResponse.json([])),
      http.post("/api/series/1/seasons/:number/search", ({ params }) => {
        searched = String(params.number);
        return HttpResponse.json({ releases: [], failures: [] });
      }),
    );
    renderAtRoute();

    const one = await screen.findByRole("button", { name: "Season 1, expand" });
    expect(one).toHaveTextContent(
      "0 of 10 with files · 3 wanted · E8 to E10 found nothing twice · season pack next",
    );
    expect(within(one).getByText("3 wanted")).toHaveClass("text-status-missing");
    await userEvent.click(screen.getByRole("button", { name: "Find season pack" }));

    const dialog = await screen.findByRole("dialog", { name: "Releases" });
    expect(within(dialog).getByText(/^MobLand · season 1 packs/)).toBeInTheDocument();
    await waitFor(() => expect(searched).toBe("1"));
  });

  it("a season's pack search opens a dialog named Releases over 'MobLand · season 1 packs'", async () => {
    serveSeries();
    let searched = "";
    server.use(
      http.get("/api/indexers", () => HttpResponse.json([])),
      http.post("/api/series/1/seasons/:number/search", ({ params }) => {
        searched = String(params.number);
        return HttpResponse.json({ releases: [], failures: [] });
      }),
    );
    renderAtRoute();

    await userEvent.click(
      await screen.findByRole("button", { name: "Find releases for season 1" }),
    );

    const dialog = await screen.findByRole("dialog", { name: "Releases" });
    expect(dialog).toHaveAccessibleDescription("MobLand · season 1 packs");
    await waitFor(() => expect(searched).toBe("1"));
  });

  it("moves the pack's reason to a line of its own on the phone", async () => {
    serveSeries();
    renderAtRoute();

    const one = await screen.findByRole("button", { name: "Season 1, expand" });
    expect(
      within(one).getByText("E8 to E10 found nothing twice · season pack next"),
    ).toBeInTheDocument();
  });

  it("names each row's list Find releases for its season or episode", async () => {
    serveSeries({
      detail: {
        ...MOBLAND.detail,
        seasons: [makeSeasonDetailView({ id: 90, number: 0 }), ...MOBLAND.detail.seasons],
      },
    });
    renderAtRoute();

    await userEvent.click(await screen.findByRole("button", { name: "Season 1, expand" }));
    const names = screen
      .getAllByRole("button", { name: /^Find releases for/ })
      .map((button) => button.getAttribute("aria-label"));
    expect(names.filter((name) => !/E\d/.test(name ?? ""))).toEqual([
      "Find releases for season 2",
      "Find releases for season 1",
      "Find releases for the specials",
    ]);
    expect(names).toEqual(
      expect.arrayContaining(["Find releases for S1E8", "Find releases for S2E8"]),
    );
    expect(new Set(names).size).toBe(names.length);
  });

  it("draws each episode row with its air day, file chip, size and note", async () => {
    stubDesktop();
    serveSeries();
    renderAtRoute();
    await screen.findByText("Birdland");

    const e1 = episodeRow("E1");
    expect(
      within(e1).getByText(/^Removed after watching \d{1,2} \w{3}( \d{4})?$/),
    ).toBeInTheDocument();
    expect(within(e1).getByText("Deleted")).toBeInTheDocument();
    expect(within(e1).getByText("None")).toBeInTheDocument();
    expect(
      within(episodeRow("E4")).getByText(
        /^Had WEB-DL 1080p · removed after watching \d{1,2} \w{3}( \d{4})?$/,
      ),
    ).toBeInTheDocument();
    const e5 = episodeRow("E5");
    expect(within(e5).getByText("WEB-DL 1080p · best quality")).toBeInTheDocument();
    expect(within(e5).getByText("Available")).toBeInTheDocument();
    expect(within(e5).getByText("2.9 GB")).toBeInTheDocument();
    const e9 = episodeRow("E9");
    expect(within(e9).getByText("Upcoming")).toBeInTheDocument();
    expect(within(e9).getByText(/^\w{3} \d{1,2} \w{3}$/)).toBeInTheDocument();
    expect(within(e9).getByRole("switch", { name: "Monitor E9" })).toBeChecked();
    expect(within(e5).getByRole("switch", { name: "Monitor E5" })).not.toBeChecked();
  });

  it("notes an episode below its cutoff is looking for a better copy, on the desktop and the phone", async () => {
    const seeking = MOBLAND.episodes.map((episode) =>
      episode.id === 205
        ? { ...episode, monitored: true, best_quality_reached: false, seeks_better_copy: true }
        : episode,
    );
    stubDesktop();
    serveSeries({ episodes: seeking });
    const desktop = renderAtRoute();
    await screen.findByText("Birdland");
    expect(within(episodeRow("E5")).getByText("Looking for a better copy")).toBeInTheDocument();
    desktop.unmount();

    vi.unstubAllGlobals();
    serveSeries({ episodes: seeking });
    renderAtRoute();
    await screen.findByText("Birdland");
    expect(episodeRow("E5")).toHaveTextContent(
      /Available · \d{1,2} \w{3} · looking for a better copy · 2\.9 GB/,
    );
  });

  it("puts the state word, day and size on the second line of a phone episode row", async () => {
    const deletedByHand = MOBLAND.episodes.map((episode) =>
      episode.id === 202 && episode.removal
        ? { ...episode, removal: { ...episode.removal, after_watching: false } }
        : episode,
    );
    serveSeries({ episodes: deletedByHand });
    renderAtRoute();
    await screen.findByText("Birdland");

    expect(episodeRow("E1")).toHaveTextContent(
      /I Wanna Be Your Dog\d{1,2} \w{3} · removed after watching$/,
    );
    expect(episodeRow("E2")).toHaveTextContent(/Song 2\d{1,2} \w{3} · deleted \d{1,2} \w{3}$/);
    const e5 = episodeRow("E5");
    expect(within(e5).getByText("Available")).toHaveClass("text-status-available");
    expect(e5).toHaveTextContent(/Available · \d{1,2} \w{3} · 2\.9 GB/);
  });

  it("monitors a season from its switch, every episode with it", async () => {
    stubDesktop();
    serveSeries();
    let body: unknown = null;
    server.use(
      http.patch("/api/series/1/seasons/2", async ({ request }) => {
        body = await request.json();
        return HttpResponse.json({ id: 2, series_id: 1, number: 2, monitored: false });
      }),
    );
    renderAtRoute();

    await userEvent.click(await screen.findByRole("switch", { name: "Monitor season 2" }));

    await waitFor(() => expect(body).toEqual({ monitored: false }));
  });

  it("monitors one episode from its row switch", async () => {
    stubDesktop();
    serveSeries();
    let body: unknown = null;
    server.use(
      http.patch("/api/series/1/episodes/201", async ({ request }) => {
        body = await request.json();
        return HttpResponse.json(makeEpisodeView({ id: 201, monitored: true }));
      }),
    );
    renderAtRoute();

    await userEvent.click(await screen.findByRole("switch", { name: "Monitor E1" }));

    await waitFor(() => expect(body).toEqual({ monitored: true }));
  });

  it("shows a failed monitor change under its row, with no toast", async () => {
    stubDesktop();
    serveSeries();
    server.use(
      http.patch("/api/series/1/episodes/201", () =>
        apiError(409, "conflict", "the episode is busy"),
      ),
    );
    renderAtRoute();

    await userEvent.click(await screen.findByRole("switch", { name: "Monitor E1" }));

    expect(await within(episodeRow("E1")).findByRole("alert")).toHaveTextContent(
      "the episode is busy",
    );
    expect(document.querySelector("[data-sonner-toast]")).toBeNull();
  });

  it("opens an episode's releases from its row", async () => {
    stubDesktop();
    serveSeries();
    server.use(
      http.get("/api/indexers", () => HttpResponse.json([])),
      http.post("/api/series/1/episodes/209/search", () =>
        HttpResponse.json({ releases: [], failures: [] }),
      ),
    );
    renderAtRoute();

    await userEvent.click(await screen.findByRole("button", { name: "Find releases for S2E9" }));

    const dialog = await screen.findByRole("dialog", { name: "Releases" });
    expect(dialog).toHaveAccessibleDescription(/^MobLand · S2E9 · Nervous Breakdown/);
  });

  function serveOneRelease() {
    const answer = () => HttpResponse.json(makeReleaseSearch([makeReleaseView()]));
    server.use(
      http.get("/api/indexers", () => HttpResponse.json([])),
      http.post("/api/series/1/search", answer),
      http.post("/api/series/1/seasons/:number/search", answer),
      http.post("/api/series/1/episodes/:id/search", answer),
    );
  }

  it.each([
    ["Find releases for S2E8", "A copy you pick replaces your WEB-DL 1080p."],
    [
      "Find releases for season 2",
      "A pack you pick fills what is missing and replaces your files that are no better. A single episode always replaces yours.",
    ],
    ["Find releases", "A season or episode you pick can replace the files you have of it."],
  ])("says what a pick replaces: %s", async (search, line) => {
    stubDesktop();
    serveSeries();
    serveOneRelease();
    renderAtRoute();

    await userEvent.click(await screen.findByRole("button", { name: search }));

    const dialog = await screen.findByRole("dialog", { name: "Releases" });
    expect(await within(dialog).findByText(line)).toBeInTheDocument();
  });

  it.each(["Find releases for S2E9", "Find season pack"])(
    "says nothing of replacing where no file is held: %s",
    async (search) => {
      stubDesktop();
      serveSeries();
      serveOneRelease();
      renderAtRoute();

      await userEvent.click(await screen.findByRole("button", { name: search }));

      const dialog = await screen.findByRole("dialog", { name: "Releases" });
      await within(dialog).findByText("1 release");
      expect(within(dialog).queryByText(/replace/)).toBeNull();
    },
  );

  it("opens the series' releases from Find releases", async () => {
    stubDesktop();
    serveSeries();
    let searched = false;
    server.use(
      http.get("/api/indexers", () => HttpResponse.json([])),
      http.post("/api/series/1/search", () => {
        searched = true;
        return HttpResponse.json({ releases: [], failures: [] });
      }),
    );
    renderAtRoute();

    await userEvent.click(await screen.findByRole("button", { name: "Find releases" }));

    expect(await screen.findByRole("dialog", { name: "Releases" })).toHaveAccessibleDescription(
      /^MobLand · /,
    );
    await waitFor(() => expect(searched).toBe(true));
  });

  it("ages the releases of an open list as time passes, with nothing sent", async () => {
    vi.useFakeTimers({
      toFake: ["Date", "setTimeout", "clearTimeout"],
      shouldAdvanceTime: true,
    });
    serveSeries();
    const release = makeReleaseView({ published_at: Math.floor(Date.now() / 1000) - 3570 });
    server.use(
      http.get("/api/indexers", () => HttpResponse.json([])),
      http.post("/api/series/1/search", () => HttpResponse.json(makeReleaseSearch([release]))),
    );
    renderAtRoute();
    await userEvent.click(await screen.findByRole("button", { name: "Find releases" }));
    await screen.findByText("under an hour");

    act(() => {
      vi.advanceTimersByTime(60_000);
    });

    expect(screen.getByText("1 hour")).toBeInTheDocument();
  });

  it("says no more that an episode is to air once its time has passed, with nothing sent", async () => {
    stubDesktop();
    vi.useFakeTimers({
      toFake: ["Date", "setTimeout", "clearTimeout"],
      shouldAdvanceTime: true,
    });
    const opened = new Date(2026, 10, 13, 20, 59, 30).getTime();
    vi.setSystemTime(opened);
    const at = new Date(opened + 30_000).toISOString();
    serveSeries({
      detail: makeSeriesDetailView({
        series: makeSeriesView({ next_airing: { at, season_number: 1, episode_number: 1 } }),
        seasons: [makeSeasonDetailView({ id: 1, number: 1 })],
      }),
      episodes: [
        makeEpisodeView({ id: 1, number: 1, season_id: 1, state: "upcoming", aired_at: at }),
      ],
      history: [],
    });
    renderAtRoute();
    await screen.findByText("S1E1 airs Fri 13 Nov");
    expect(await screen.findByText("Fri 13 Nov")).toBeInTheDocument();

    act(() => {
      vi.advanceTimersByTime(60_000);
    });

    expect(screen.queryByText(/S1E1 airs|Fri 13 Nov/)).toBeNull();
    expect(screen.getByText("13 Nov")).toBeInTheDocument();
  });

  it("dates its history anew as time passes, with nothing sent", async () => {
    vi.useFakeTimers({
      toFake: ["Date", "setTimeout", "clearTimeout"],
      shouldAdvanceTime: true,
    });
    const opened = new Date(2026, 11, 1, 12).getTime();
    vi.setSystemTime(opened);
    // A day is written with its year once it lies more than 182 days back: here 30 s from now.
    const at = new Date(opened - 182 * 86_400_000 + 30_000).toISOString();
    const [row] = MOBLAND.history;
    if (row === undefined) {
      throw new Error("a history row expected");
    }
    serveSeries({ history: [{ ...row, created_at: at }] });
    renderAtRoute();
    await screen.findByText("2 Jun");

    act(() => {
      vi.advanceTimersByTime(60_000);
    });

    expect(screen.getByText("2 Jun 2026")).toBeInTheDocument();
  });

  it("opens a filed episode's files and deletes one", async () => {
    stubDesktop();
    serveSeries();
    let deleteUrl = "";
    server.use(
      http.delete("/api/series/1/episodes/205/files/1", ({ request }) => {
        deleteUrl = request.url;
        return HttpResponse.json({ blocklisted: false, blocklist_unresolved: false });
      }),
    );
    renderAtRoute();

    await userEvent.click(await screen.findByRole("button", { name: "Show the files of E5" }));
    const name = "MobLand - S02E05 - Birdland WEBDL-1080p.mkv";
    expect(await screen.findByText(name)).toBeInTheDocument();
    expect(screen.getByText("WEB-DL 1080p · 2.9 GB")).toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: `Delete ${name}` }));
    const dialog = await screen.findByRole("dialog");
    expect(within(dialog).getByText("E5 · 2.9 GB")).toBeInTheDocument();
    await userEvent.click(within(dialog).getByRole("button", { name: "Delete file" }));

    await waitFor(() => expect(deleteUrl).not.toBe(""));
    expect(new URL(deleteUrl).searchParams.get("delete_from_disk")).toBe("true");
  });

  it("opens the season of the episode a link names, and marks its row", async () => {
    const scrolled = vi.spyOn(Element.prototype, "scrollIntoView").mockReturnValue(undefined);
    serveSeries();
    renderAtRoute("/admin/series/1?episode=109");

    expect(await screen.findByRole("list", { name: "Season 1" })).toBeInTheDocument();
    expect(screen.queryByRole("list", { name: "Season 2" })).toBeNull();
    expect(episodeRow("E9")).toHaveAttribute("aria-current", "true");
    expect(scrolled).toHaveBeenCalled();
  });

  it("scrolls to that episode once, not for its season folded open nor on the way back", async () => {
    const scrolled = vi.spyOn(Element.prototype, "scrollIntoView").mockReturnValue(undefined);
    serveSeries();
    const user = userEvent.setup();
    renderWithProviders(
      <>
        <Routes>
          <Route path="/admin/series/:id" element={<SeriesDetail />} />
          <Route path="/admin/series" element={<div>Series list page</div>} />
        </Routes>
        <BrowserBack />
      </>,
      ["/admin/series/1?episode=109"],
    );
    await screen.findByRole("list", { name: "Season 1" });
    expect(scrolled).toHaveBeenCalledTimes(1);

    await user.click(screen.getByRole("button", { name: "Season 1, collapse" }));
    await user.click(screen.getByRole("button", { name: "Season 1, expand" }));
    expect(screen.getByRole("list", { name: "Season 1" })).toBeInTheDocument();
    await user.click(screen.getByRole("link", { name: "Series" }));
    expect(screen.getByText("Series list page")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Browser back" }));

    expect(await screen.findByRole("list", { name: "Season 1" })).toBeInTheDocument();
    expect(scrolled).toHaveBeenCalledTimes(1);
  });

  it("flips new seasons and re-reads the series", async () => {
    serveSeries();
    const on = MOBLAND.detail;
    const off = { ...on, new_seasons: { monitored: false, season_number: 3 } };
    let sent: unknown;
    server.use(
      http.get("/api/series/1", () => HttpResponse.json(sent === undefined ? on : off)),
      http.patch("/api/series/1", async ({ request }) => {
        sent = await request.json();
        return HttpResponse.json(off.series);
      }),
    );
    renderAtRoute();

    const card = await screen.findByRole("switch", { name: "New seasons" });
    expect(card).toBeChecked();
    expect(card).toHaveAccessibleDescription("Season 3 downloads when it airs");
    // The name and the caption are the switch's own label.
    await userEvent.click(screen.getByText("New seasons"));

    await waitFor(() => expect(card).not.toBeChecked());
    expect(card).toHaveAccessibleDescription("Season 3 won't download");
    expect(sent).toEqual({ new_seasons: false });
  });

  it.each([
    {
      why: "TMDB not answering",
      failure: () => apiError(502, "upstream", "an upstream service failed"),
      words: "Couldn't read this series from TMDB, so nothing changed. Try again.",
    },
    {
      why: "the server's own reason",
      failure: () => apiError(503, "unavailable", "tv library disabled"),
      words: "tv library disabled",
    },
    {
      why: "no answer at all",
      failure: () => HttpResponse.error(),
      words: "Couldn't change new seasons.",
    },
  ])("shows why the switch could not change: $why", async ({ failure, words }) => {
    serveSeries({
      detail: { ...MOBLAND.detail, new_seasons: { monitored: false, season_number: 3 } },
    });
    server.use(http.patch("/api/series/1", failure));
    renderAtRoute();

    await userEvent.click(await screen.findByRole("switch", { name: "New seasons" }));

    expect(await screen.findByRole("alert")).toHaveTextContent(words);
    expect(screen.getByRole("switch", { name: "New seasons" })).not.toBeChecked();
    expect(document.querySelector("[data-sonner-toast]")).toBeNull();
  });

  it("has no switch for an ended series", async () => {
    serveSeries({ detail: { ...MOBLAND.detail, new_seasons: null } });
    renderAtRoute();

    await screen.findByRole("switch", { name: "Monitor season 2" });
    expect(screen.queryByText("New seasons")).toBeNull();
  });

  it("lists the history newest first, four rows then the earlier events", async () => {
    stubDesktop();
    serveSeries();
    renderAtRoute();

    expect(await screen.findByText("Imported S2E8 · We Don't Talk Anymore")).toBeInTheDocument();
    expect(
      screen.getByText("MobLand S02E08 We Dont Talk Anymore 1080p AMZN WEB-DL DDP5 1 H 264-RAWR"),
    ).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "75 earlier events" })).toBeInTheDocument();
  });

  it.each([
    ["stalled: no download progress within the stall TTL", "Stopped moving"],
    [
      "import conflict: /library/tv/MobLand/Season 2/MobLand - S02E08.mkv already exists",
      "Another file has its name",
    ],
  ])("says why a download failed in plain words: %s", async (error, words) => {
    stubDesktop();
    const [row] = MOBLAND.history;
    if (row === undefined) {
      throw new Error("a history row expected");
    }
    serveSeries({ history: [{ ...row, event: "failed", error, quality: null }] });
    renderAtRoute();

    expect(await screen.findByText(words)).toBeInTheDocument();
    expect(screen.queryByText(error)).toBeNull();
  });

  it("lists three history rows on the phone, each its event and episode", async () => {
    serveSeries();
    renderAtRoute();

    expect(await screen.findByText("Imported S2E8")).toBeInTheDocument();
    expect(screen.getByText("Grabbed S2E8")).toBeInTheDocument();
    expect(screen.getByText("Imported S2E7")).toBeInTheDocument();
    expect(screen.queryByText("Grabbed S2E7")).toBeNull();
    expect(screen.getByRole("button", { name: "76 earlier events" })).toBeInTheDocument();
  });

  it("reads the history once, with no polling", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const calls = serveSeries();
    renderAtRoute();
    await waitFor(() => expect(calls.history).toBe(1));

    await vi.advanceTimersByTimeAsync(16_000);

    expect(calls.history).toBe(1);
  });

  it("searches the missing episodes and confirms what it grabbed", async () => {
    stubDesktop();
    serveSeries();
    server.use(
      http.post("/api/series/1/search-missing", () =>
        HttpResponse.json({
          considered: 3,
          grabbed: 2,
          rejected: 1,
          errored: 0,
          unmatched: 0,
          unreached: 0,
        }),
      ),
    );
    renderAtRoute();

    await userEvent.click(await screen.findByRole("button", { name: "Search missing" }));

    expect(await screen.findByText("Downloading 2 releases for “MobLand”")).toBeInTheDocument();
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("shows a failed Search missing under the header, not in a toast", async () => {
    stubDesktop();
    serveSeries();
    server.use(
      http.post("/api/series/1/search-missing", () =>
        HttpResponse.json({
          considered: 0,
          grabbed: 0,
          rejected: 0,
          errored: 1,
          unmatched: 0,
          unreached: 0,
        }),
      ),
    );
    renderAtRoute();

    await userEvent.click(await screen.findByRole("button", { name: "Search missing" }));

    const header = within(screen.getByRole("banner"));
    expect(await header.findByRole("alert")).toHaveTextContent("The search failed.");
    expect(document.querySelector("[data-sonner-toast]")).toBeNull();
  });

  it("refreshes the metadata from More and confirms what it found", async () => {
    stubDesktop();
    serveSeries();
    server.use(
      http.post("/api/series/1/refresh", () =>
        HttpResponse.json({ series: makeSeriesView(), new_seasons: 1, new_episodes: 8 }),
      ),
    );
    renderAtRoute();

    await userEvent.click(await screen.findByRole("button", { name: "More actions" }));
    await userEvent.click(await screen.findByRole("menuitem", { name: "Refresh metadata" }));

    expect(
      await screen.findByText("Metadata refreshed: 1 new season, 8 new episodes"),
    ).toBeInTheDocument();
  });

  it("shows a failed refresh under the header", async () => {
    stubDesktop();
    serveSeries();
    server.use(
      http.post("/api/series/1/refresh", () => apiError(502, "error", "tmdb answered 502")),
    );
    renderAtRoute();

    await userEvent.click(await screen.findByRole("button", { name: "More actions" }));
    await userEvent.click(await screen.findByRole("menuitem", { name: "Refresh metadata" }));

    expect(await screen.findByRole("alert")).toHaveTextContent("tmdb answered 502");
  });

  it("deletes the series with its files once ticked, then goes back to the list", async () => {
    stubDesktop();
    serveSeries();
    let deleteUrl = "";
    server.use(
      http.delete("/api/series/1", ({ request }) => {
        deleteUrl = request.url;
        return new HttpResponse(null, { status: 204 });
      }),
    );
    renderAtRoute();
    await screen.findByText("Birdland");

    await userEvent.click(screen.getByRole("button", { name: "More actions" }));
    await userEvent.click(await screen.findByRole("menuitem", { name: "Delete series" }));
    const dialog = await screen.findByRole("dialog", { name: "Delete MobLand?" });
    expect(
      within(dialog).getByText("MobLand, its 20 episodes and their history leave cider."),
    ).toBeInTheDocument();
    const box = within(dialog).getByRole("checkbox", { name: "Also delete files" });
    expect(box).not.toBeChecked();
    expect(box).toHaveAccessibleDescription("");
    await userEvent.click(box);
    await userEvent.click(within(dialog).getByRole("button", { name: "Delete series" }));

    expect(await screen.findByText("Series list page")).toBeInTheDocument();
    expect(new URL(deleteUrl).searchParams.get("delete_files")).toBe("true");
  });

  it("reads nothing of a deleted series again, and marks Home and the calendar stale", async () => {
    stubDesktop();
    serveSeries();
    let deleted = false;
    const readsAfter: string[] = [];
    const record = ({ request }: { request: Request }) => {
      const path = new URL(request.url).pathname;
      if (deleted && request.method === "GET" && path.startsWith("/api/series/1")) {
        readsAfter.push(path);
      }
    };
    server.events.on("request:start", record);
    server.use(
      http.delete("/api/series/1", () => {
        deleted = true;
        return new HttpResponse(null, { status: 204 });
      }),
    );
    const queryClient = clientHoldingHome();
    renderAtRoute("/admin/series/1", queryClient);
    await screen.findByText("Birdland");

    await userEvent.click(screen.getByRole("button", { name: "More actions" }));
    await userEvent.click(await screen.findByRole("menuitem", { name: "Delete series" }));
    const dialog = await screen.findByRole("dialog", { name: "Delete MobLand?" });
    await userEvent.click(within(dialog).getByRole("button", { name: "Delete series" }));
    await screen.findByText("Series list page");
    await screen.findByText("Deleted “MobLand”");
    server.events.removeListener("request:start", record);

    expect({ readsAfter, stale: staleHomeReads(queryClient) }).toEqual({
      readsAfter: [],
      stale: { home: true, calendar: true },
    });
  });

  it("sets the release names from More, and a reopen shows the names saved", async () => {
    stubDesktop();
    let stored: SeriesView["aliases"] = [];
    serveSeries();
    server.use(
      http.get("/api/series/1", () =>
        HttpResponse.json({
          ...MOBLAND.detail,
          series: { ...MOBLAND.detail.series, aliases: stored },
        }),
      ),
      http.put("/api/series/1/aliases", async ({ request }) => {
        const body = (await request.json()) as { aliases: { title: string; year?: number }[] };
        stored = body.aliases.map((alias) => ({ title: alias.title, year: alias.year ?? null }));
        return HttpResponse.json({ ...MOBLAND.detail.series, aliases: stored });
      }),
    );
    renderAtRoute();
    await screen.findByText("Birdland");

    await userEvent.click(screen.getByRole("button", { name: "More actions" }));
    await userEvent.click(await screen.findByRole("menuitem", { name: "Release names" }));
    const dialog = await screen.findByRole("dialog", { name: "Release names" });
    await userEvent.click(within(dialog).getByRole("button", { name: "Add a name" }));
    await userEvent.type(
      within(dialog).getByRole("textbox", { name: "Release name 1" }),
      "MobLand Origins",
    );
    await userEvent.type(within(dialog).getByRole("textbox", { name: "Year 1" }), "2026");
    await userEvent.click(within(dialog).getByRole("button", { name: "Save" }));
    expect(await screen.findByText("Release names saved")).toBeInTheDocument();
    await waitFor(() =>
      expect(screen.queryByRole("dialog", { name: "Release names" })).not.toBeInTheDocument(),
    );

    await userEvent.click(screen.getByRole("button", { name: "More actions" }));
    await userEvent.click(await screen.findByRole("menuitem", { name: "Release names" }));
    const reopened = await screen.findByRole("dialog", { name: "Release names" });
    expect(within(reopened).getByRole("textbox", { name: "Release name 1" })).toHaveValue(
      "MobLand Origins",
    );
    expect(within(reopened).getByRole("textbox", { name: "Year 1" })).toHaveValue("2026");
  });

  it("opens the release names afresh each time, dropping what was typed and not saved", async () => {
    stubDesktop();
    serveSeries();
    renderAtRoute();
    await screen.findByText("Birdland");

    await userEvent.click(screen.getByRole("button", { name: "More actions" }));
    await userEvent.click(await screen.findByRole("menuitem", { name: "Release names" }));
    const dialog = await screen.findByRole("dialog", { name: "Release names" });
    await userEvent.click(within(dialog).getByRole("button", { name: "Add a name" }));
    await userEvent.type(
      within(dialog).getByRole("textbox", { name: "Release name 1" }),
      "Not saved",
    );
    await userEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
    await userEvent.click(await screen.findByRole("button", { name: "Discard" }));
    await waitFor(() =>
      expect(screen.queryByRole("dialog", { name: "Release names" })).not.toBeInTheDocument(),
    );

    await userEvent.click(screen.getByRole("button", { name: "More actions" }));
    await userEvent.click(await screen.findByRole("menuitem", { name: "Release names" }));
    const reopened = await screen.findByRole("dialog", { name: "Release names" });
    expect(within(reopened).queryByRole("textbox")).not.toBeInTheDocument();
    expect(within(reopened).getByText("No release names yet.")).toBeInTheDocument();
  });

  it("opens the delete dialog without reading the series' files again", async () => {
    stubDesktop();
    const calls = serveSeries();
    renderAtRoute();
    await screen.findByText("Birdland");
    await waitFor(() => expect(calls.ownedFiles).toBe(1));

    await userEvent.click(screen.getByRole("button", { name: "More actions" }));
    await userEvent.click(await screen.findByRole("menuitem", { name: "Delete series" }));
    const dialog = await screen.findByRole("dialog", { name: "Delete MobLand?" });
    await within(dialog).findByRole("checkbox");

    expect(calls.ownedFiles).toBe(1);
  });

  it("shows a failed episodes or history read in its own band, the rest of the page standing", async () => {
    stubDesktop();
    serveSeries();
    const failed = (message: string) => () => apiError(500, "internal", message);
    server.use(
      http.get("/api/series/1/episodes", failed("the episodes are locked")),
      http.get("/api/series/1/history", failed("the history is locked")),
    );
    renderAtRoute();

    expect(await screen.findByText("the episodes are locked")).toBeInTheDocument();
    expect(await screen.findByText("the history is locked")).toBeInTheDocument();
    expect(screen.getByText("Couldn't load episodes")).toBeInTheDocument();
    expect(screen.getByText("Couldn't load history")).toBeInTheDocument();
    expect(screen.getAllByRole("button", { name: "Retry" })).toHaveLength(2);
    expect(screen.getByRole("heading", { level: 1, name: "MobLand" })).toBeInTheDocument();
  });

  it("names a failed files or profiles read where its value would be", async () => {
    stubDesktop();
    serveSeries();
    server.use(
      http.get("/api/series/1/owned-files", () =>
        apiError(500, "internal", "the files are locked"),
      ),
      http.get("/api/quality-profiles", () => apiError(500, "internal", "the profiles are locked")),
    );
    renderAtRoute();

    const files = await screen.findByText("the files are locked");
    expect(files).toHaveAttribute("role", "alert");
    expect(files.parentElement).toHaveTextContent("4 of 20 episodes · the files are locked");
    const profiles = await screen.findByText("the profiles are locked");
    expect(profiles.parentElement).toHaveTextContent(
      "2025 · Paramount+ · Continuing · the profiles are locked",
    );
  });

  it("says a series with no seasons has none", async () => {
    serveSeries({ detail: makeSeriesDetailView({ seasons: [] }), episodes: [], history: [] });
    renderAtRoute();

    expect(await screen.findByText("No seasons")).toBeInTheDocument();
  });

  it("names the specials last", async () => {
    stubDesktop();
    serveSeries({
      detail: makeSeriesDetailView({
        seasons: [
          makeSeasonDetailView({ id: 7, number: 0 }),
          makeSeasonDetailView({ id: 8, number: 1 }),
        ],
      }),
      episodes: [],
      history: [],
    });
    renderAtRoute();

    const one = await screen.findByRole("button", { name: "Season 1, collapse" });
    const specials = screen.getByRole("button", { name: "Specials, expand" });
    expect(one.compareDocumentPosition(specials) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });
});
