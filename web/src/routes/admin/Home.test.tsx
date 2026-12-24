import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";

import type { HomeView } from "@/lib/api";
import {
  apiError,
  makeArrived,
  makeCalendarAlbum,
  makeCalendarEntry,
  makeCalendarMovie,
  makeEpisodeView,
  makeHomeView,
  makeMovie,
  makeQueueItem,
  makeReleaseSearch,
  makeSeriesView,
} from "@/test/fixtures";
import {
  homeToday,
  libraryPanel,
  needsYouRows,
  nextWeeks,
  renderHome,
  serveHome,
} from "@/test/home";
import { makeHomeMockup } from "@/test/mockups/home";
import { makeUpcomingMockup } from "@/test/mockups/upcoming";
import { stubDesktop } from "@/test/music";
import { server } from "@/test/server";

const EMPTY_HOME = makeHomeView({
  library: { movies: 0, series: 0, artists: 0, albums: 0, has_titles: false, free_bytes: 0 },
});

beforeEach(() => {
  vi.useFakeTimers({ now: homeToday, toFake: ["Date"] });
});

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

const MISSING_YESTERDAY = makeCalendarEntry({
  series: makeSeriesView({ id: 81, title: "Severance" }),
  episode: makeEpisodeView({
    id: 8101,
    state: "missing",
    aired_at: new Date(2026, 10, 10).toISOString(),
  }),
});

function arrivedCard(): Promise<HTMLElement> {
  return screen.findByRole("region", { name: "Arrived this week" });
}

function tilesOf(card: HTMLElement): (string | null)[][] {
  return within(within(card).getByRole("list", { name: "Arrived this week" }))
    .getAllByRole("link")
    .map((tile) => [tile.textContent, tile.getAttribute("href")]);
}

function arrivedHome(arrived: Partial<HomeView["arrived"]>): HomeView {
  return { ...makeHomeMockup(), arrived: makeArrived(arrived) };
}

function arrivedMovie(at: Date): HomeView["arrived"]["movies"][number] {
  return { id: 42, title: "Dune", poster_url: null, arrived_at: at.getTime() / 1000 };
}

describe("Home's list", () => {
  it("lists the next 4 weeks by day", async () => {
    stubDesktop();
    const { asked } = serveHome();
    renderHome();

    expect(await screen.findByRole("heading", { level: 1, name: "Home" })).toBeInTheDocument();
    const region = await nextWeeks();
    expect(
      within(region)
        .getAllByRole("heading", { level: 3 })
        .map((h) => h.textContent),
    ).toEqual([
      "TodayWed 11 Nov",
      "Fri 13 Nov",
      "Tue 17 Nov",
      "Thu 19 Nov",
      "Fri 20 Nov",
      "Wed 25 Nov",
      "Fri 27 Nov",
      "Fri 4 Dec",
      "Tue 8 Dec",
    ]);
    expect(within(region).getByText("aired today · last searched 08:04")).toHaveClass(
      "text-status-missing",
    );
    expect(new Set(asked)).toEqual(new Set(["past", "next", "after"]));
  });

  it("leads with an episode the last 7 days still miss, counted by no chip", async () => {
    stubDesktop();
    serveHome({ calendar: { ...makeUpcomingMockup(homeToday), past: [MISSING_YESTERDAY] } });
    const user = userEvent.setup();
    renderHome();

    const region = await nextWeeks();
    await within(region).findByText("The Altruists");
    const [first, second] = within(region).getAllByRole("heading", { level: 3 });
    expect([first?.textContent, second?.textContent]).toEqual(["Tue 10 Nov", "TodayWed 11 Nov"]);
    const row = within(region)
      .getByRole("link", { name: /^Severance/ })
      .closest("li");
    if (row === null) throw new Error("the missing episode's row");
    expect(within(row).getByText("Missing")).toBeInTheDocument();
    expect(within(row).getByText("aired 10 Nov · not searched yet")).toHaveClass(
      "text-status-missing",
    );
    expect(within(row).getByRole("button", { name: "Find releases" })).toBeInTheDocument();
    expect(screen.getByRole("radio", { name: "All 30" })).toBeInTheDocument();

    await user.click(screen.getByRole("radio", { name: /Movies/ }));

    expect(within(region).queryByText("Severance")).toBeNull();
  });

  it("counts each chip over the next 4 weeks and narrows the list to one kind", async () => {
    stubDesktop();
    serveHome();
    const user = userEvent.setup();
    renderHome();

    const chips = await screen.findByRole("radiogroup", { name: "Show" });
    await waitFor(() =>
      expect(
        within(chips)
          .getAllByRole("radio")
          .map((c) => c.textContent),
      ).toEqual(["All 30", "Episodes 24", "Movies 4", "Albums 2"]),
    );
    await user.click(within(chips).getByRole("radio", { name: /Movies/ }));

    const region = await nextWeeks();
    expect(
      within(region)
        .getAllByRole("link")
        .map((l) => l.getAttribute("href")),
    ).toEqual(["/admin/movies/22", "/admin/movies/23", "/admin/movies/24", "/admin/movies/25"]);
  });

  it("writes no Upcoming, an opened drop included, and keeps a row's other states", async () => {
    stubDesktop();
    serveHome();
    const user = userEvent.setup();
    renderHome();

    const region = await nextWeeks();
    const [drop] = await within(region).findAllByRole("button", { name: /8 episodes/ });
    if (!drop) throw new Error("a drop expander");
    await user.click(drop);

    expect(within(region).queryByText("Upcoming")).toBeNull();
    expect(within(region).getAllByText("Missing")).toHaveLength(1);
    expect(within(region).getAllByText("Available")).toHaveLength(1);
  });

  it("says since when a movie is in cinemas, with no state and no Find releases", async () => {
    stubDesktop();
    serveHome();
    renderHome();

    const wildwood = await within(await nextWeeks()).findByRole("link", { name: /^Wildwood/ });
    expect(wildwood).toHaveTextContent(
      "Digital release · in cinemas since 30 Oct · cider already searches for it, last searched today",
    );
    const row = wildwood.closest("li");
    expect(row && within(row).queryByText("Missing")).toBeNull();
    expect(row && within(row).queryByRole("button")).toBeNull();
  });

  it("opens a drop's episodes from its row", async () => {
    stubDesktop();
    serveHome();
    const user = userEvent.setup();
    renderHome();

    const region = await nextWeeks();
    const [altruists] = await within(region).findAllByRole("button", { name: /8 episodes/ });
    expect(within(region).getByText("Season 1 · all 8 episodes · Netflix")).toBeInTheDocument();
    if (!altruists) throw new Error("a drop expander");
    expect(altruists).toHaveAttribute("aria-expanded", "false");

    await user.click(altruists);

    expect(altruists).toHaveAttribute("aria-expanded", "true");
    const episodes = document.getElementById(altruists.getAttribute("aria-controls") ?? "");
    expect(episodes && within(episodes).getAllByRole("link")).toHaveLength(8);
    expect(episodes && within(episodes).getAllByRole("link")[0]).toHaveAttribute(
      "href",
      "/admin/series/15?episode=15101",
    );
  });

  it("shows the 4 weeks after on request", async () => {
    stubDesktop();
    serveHome();
    const user = userEvent.setup();
    renderHome();

    const region = await nextWeeks();
    const more = await within(region).findByRole("button", {
      name: "Show the 4 weeks after · 4 releases",
    });
    const before = within(region).getAllByRole("heading", { level: 3 }).length;

    await user.click(more);

    expect(within(region).getAllByRole("heading", { level: 3 })).toHaveLength(before + 3);
    expect(within(region).queryByRole("button", { name: /Show the 4 weeks after/ })).toBeNull();
  });

  function findReleasesOf(region: HTMLElement, line: RegExp): Promise<HTMLElement> {
    return waitFor(() => {
      const row = within(region)
        .getAllByRole("listitem")
        .find((item) => line.test(item.textContent));
      if (row === undefined) throw new Error(`no row reads ${String(line)}`);
      return within(row).getByRole("button", { name: "Find releases" });
    });
  }

  it("offers Find releases on a missing episode", async () => {
    stubDesktop();
    serveHome();
    const searched: string[] = [];
    server.use(
      http.post("/api/series/:id/episodes/:episodeId/search", ({ params }) => {
        searched.push(`${String(params.id)}/${String(params.episodeId)}`);
        return HttpResponse.json(makeReleaseSearch([]));
      }),
      http.get("/api/indexers", () => HttpResponse.json([])),
      http.get("/api/quality-profiles", () => HttpResponse.json([])),
    );
    const user = userEvent.setup();
    renderHome();

    const region = await nextWeeks();
    await user.click(await findReleasesOf(region, /S29E5/));

    const dialog = await screen.findByRole("dialog", { name: "Releases" });
    expect(dialog).toHaveAccessibleDescription("South Park · S29E5 · We Be Clubbin’");
    await waitFor(() => expect(searched).toEqual(["11/13905"]));
  });

  it("finds releases for a missing movie from its row", async () => {
    stubDesktop();
    serveHome({
      calendar: {
        past: [],
        next: [
          makeCalendarMovie({
            movie: makeMovie({ id: 25, title: "Wildwood", state: "missing" }),
            release: "physical",
            date: homeToday.toISOString(),
            search: { kind: "open" },
          }),
        ],
        after: [],
      },
    });
    const searched: string[] = [];
    server.use(
      http.post("/api/movies/:id/search", ({ params }) => {
        searched.push(String(params.id));
        return HttpResponse.json(makeReleaseSearch([]));
      }),
      http.get("/api/indexers", () => HttpResponse.json([])),
      http.get("/api/quality-profiles", () => HttpResponse.json([])),
    );
    const user = userEvent.setup();
    renderHome();

    const region = await nextWeeks();
    await user.click(await findReleasesOf(region, /^Wildwood/));

    const dialog = await screen.findByRole("dialog", { name: "Releases" });
    expect(within(dialog).getByText(/Wildwood/)).toBeInTheDocument();
    await waitFor(() => expect(searched).toEqual(["25"]));
  });

  it("says how far a movie and an album are that download now, and offers no releases", async () => {
    stubDesktop();
    const downloading = { kind: "downloading" } as const;
    const movie = (id: number, title: string, date: Date) =>
      makeCalendarMovie({
        movie: makeMovie({ id, title, state: "downloading" }),
        release: "digital",
        date: date.toISOString(),
        search: { kind: "open" },
      });
    serveHome({
      queue: [
        makeQueueItem({ id: "q1", movie_id: 25, progress: 0.45, state: downloading }),
        makeQueueItem({ id: "q2", album_id: 31, progress: 0.8, state: downloading }),
      ],
      calendar: {
        past: [movie(26, "Caught Stealing", new Date(2026, 10, 9))],
        next: [
          movie(25, "Wildwood", homeToday),
          makeCalendarAlbum({ id: 31, state: "downloading", date: homeToday.toISOString() }),
        ],
        after: [],
      },
    });
    renderHome();

    const region = await nextWeeks();
    expect(await within(region).findByText("Downloading 45%")).toBeVisible();
    expect(within(region).getByText("Downloading 80%")).toBeVisible();
    expect(within(region).getByRole("link", { name: /^Wildwood/ })).toHaveTextContent(
      /^WildwoodDigital release$/,
    );
    expect(within(region).queryByText("Caught Stealing")).toBeNull();
    expect(screen.queryByRole("button", { name: /^Find releases/ })).toBeNull();
  });

  it("says where the list failed, beside the rest of the page", async () => {
    stubDesktop();
    serveHome({
      calendar: {
        ...makeUpcomingMockup(homeToday),
        next: () => apiError(500, "internal", "The calendar could not be read."),
      },
    });
    renderHome();

    const region = await nextWeeks();
    expect(await within(region).findByText("The calendar could not be read.")).toBeInTheDocument();
    expect(within(region).getByRole("button", { name: "Retry" })).toBeInTheDocument();
    expect(await arrivedCard()).toBeInTheDocument();
    expect(await needsYouRows()).toHaveLength(4);
  });

  it("shows a failed read of the last 7 days as its own error card", async () => {
    stubDesktop();
    serveHome({
      calendar: {
        ...makeUpcomingMockup(homeToday),
        past: () => apiError(500, "internal", "The last week could not be read."),
      },
    });
    renderHome();

    expect(await screen.findByText("The last week could not be read.")).toBeInTheDocument();
    expect(screen.getAllByRole("button", { name: "Retry" })).toHaveLength(1);
    expect(await within(await nextWeeks()).findByText("Wildwood")).toBeInTheDocument();
  });

  it("says when nothing comes out in the next 4 weeks, and of which kind", async () => {
    stubDesktop();
    serveHome({ calendar: { past: [], next: [], after: [] } });
    const user = userEvent.setup();
    renderHome();

    const region = await nextWeeks();
    expect(await within(region).findByText("Nothing coming up")).toBeInTheDocument();
    for (const kind of ["Episodes", "Movies", "Albums"]) {
      await user.click(within(region).getByRole("radio", { name: `${kind} 0` }));
      expect(within(region).getByText(`No ${kind.toLowerCase()} coming up`)).toBeInTheDocument();
    }
  });

  it("opens the calendar feed from the header's button", async () => {
    stubDesktop();
    serveHome();
    const user = userEvent.setup();
    renderHome();

    await user.click(await screen.findByRole("button", { name: "Calendar feed" }));

    const dialog = await screen.findByRole("dialog", { name: "Calendar feed" });
    expect(await within(dialog).findByText("Family calendar")).toBeInTheDocument();
  });

  it("welcomes an operator whose library is empty in place of the list, Needs you still showing", async () => {
    stubDesktop();
    serveHome({
      home: makeHomeView({
        attention: { ...makeHomeMockup().attention },
        library: EMPTY_HOME.library,
      }),
      calendar: { past: [], next: [], after: [] },
    });
    renderHome();

    expect(await screen.findByText("Welcome to cider")).toBeInTheDocument();
    expect(screen.queryByRole("region", { name: "Next 4 weeks" })).toBeNull();
    expect(screen.queryByRole("radiogroup", { name: "Show" })).toBeNull();
    expect(await needsYouRows()).toHaveLength(4);
  });

  it.each([
    {
      set: "the TMDB key",
      setup: { has_tmdb_key: true },
      offers: ["Add a movie", "Add a series"],
    },
    {
      set: "the MusicBrainz email",
      setup: { has_musicbrainz_contact: true },
      offers: ["Add an artist"],
    },
    {
      set: "both",
      setup: { has_tmdb_key: true, has_musicbrainz_contact: true },
      offers: ["Add a movie", "Add a series", "Add an artist"],
    },
  ])("offers only the titles that can be added with $set set", async ({ setup, offers }) => {
    stubDesktop();
    serveHome({ home: EMPTY_HOME, setup });
    renderHome();

    const buttons = await screen.findAllByRole("button", { name: /^Add an? / });
    expect(buttons.map((button) => button.textContent)).toEqual(offers);
    expect(buttons.map((button) => button.getAttribute("data-variant"))).toEqual(
      offers.map((_, index) => (index === 0 ? "default" : "outline")),
    );
  });

  it("offers the TMDB key while neither is set, and lists what is not set up", async () => {
    stubDesktop();
    serveHome({
      home: {
        ...EMPTY_HOME,
        attention: {
          ...EMPTY_HOME.attention,
          setup_gaps: ["root_folder", "tmdb_api_key", "download_client", "indexer"],
        },
      },
    });
    renderHome();

    const needs = await needsYouRows();
    expect(needs.map((row) => row.getAttribute("href"))).toEqual([
      "/admin/settings/library#root-folders",
      "/admin/settings/plex#metadata",
      "/admin/settings/downloading#download-clients",
      "/admin/settings/sources#indexers",
    ]);
    const key = await screen.findByRole("link", { name: "Add TMDB key" });
    expect(key).toHaveAttribute("href", "/admin/settings/plex#metadata");
    expect(screen.queryByRole("button", { name: /^Add an? / })).toBeNull();
  });

  it("keeps the list while titles are known and nothing is on disk", async () => {
    stubDesktop();
    serveHome({
      home: makeHomeView({
        library: {
          movies: 0,
          series: 0,
          artists: 0,
          albums: 0,
          has_titles: true,
          free_bytes: 0,
        },
      }),
    });
    renderHome();

    expect(await within(await nextWeeks()).findByText("Wildwood")).toBeInTheDocument();
    expect(screen.getByRole("link", { name: "0 Movies" })).toBeInTheDocument();
    expect(screen.queryByText("Welcome to cider")).toBeNull();
  });
});

describe("Arrived this week", () => {
  it("shows the posters of the movies, then of the series, with the albums in its line", async () => {
    stubDesktop();
    serveHome();
    renderHome();

    const card = await arrivedCard();
    expect(
      within(card).getByRole("link", {
        name: /^Arrived this week 2 movies · 11 episodes · 30 albums$/,
      }),
    ).toHaveAttribute("href", "/admin/downloads?history=imported#history");
    expect(tilesOf(card)).toEqual([
      ["Dune Sat 7 Nov", "/admin/movies/42"],
      ["Dune: Part Two Sat 7 Nov", "/admin/movies/43"],
      ["The Promised Land 8 episodes", "/admin/series/52"],
      ["MobLand S2E10", "/admin/series/13?episode=13210"],
      ["Tulsa King S4E10", "/admin/series/12?episode=12410"],
      ["12 12 12 S1E7", "/admin/series/47?episode=47107"],
    ]);
  });

  it("says Today of a movie that came today", async () => {
    stubDesktop();
    serveHome({ home: arrivedHome({ movies: [arrivedMovie(homeToday)] }) });
    renderHome();

    expect(tilesOf(await arrivedCard())).toEqual([["Dune Today", "/admin/movies/42"]]);
  });

  it("is its header alone when only albums came", async () => {
    stubDesktop();
    serveHome({ home: arrivedHome({ albums: 42 }) });
    renderHome();

    const card = await arrivedCard();
    expect(within(card).getByText("42 albums")).toBeInTheDocument();
    expect(within(card).queryByRole("list")).toBeNull();
  });

  it("stays whole whatever the chips of the coming weeks narrow", async () => {
    stubDesktop();
    serveHome();
    const user = userEvent.setup();
    renderHome();

    const card = await arrivedCard();
    const chips = within(await nextWeeks()).getByRole("radiogroup", { name: "Show" });
    for (const kind of [/Episodes/, /Movies/, /Albums/]) {
      await user.click(within(chips).getByRole("radio", { name: kind }));
      expect(within(card).getByText("2 movies · 11 episodes · 30 albums")).toBeInTheDocument();
      expect(tilesOf(card)).toHaveLength(6);
    }
  });

  it("stays when nothing of the chip's kind arrived", async () => {
    stubDesktop();
    serveHome({ home: arrivedHome({ albums: 1 }) });
    const user = userEvent.setup();
    renderHome();

    const card = await arrivedCard();
    await user.click(screen.getByRole("radio", { name: /Movies/ }));

    expect(within(card).getByText("1 album")).toBeInTheDocument();
  });

  it("is absent when nothing arrived", async () => {
    stubDesktop();
    serveHome({ home: arrivedHome({}) });
    renderHome();

    expect(await within(await nextWeeks()).findByText("Wildwood")).toBeInTheDocument();
    expect(await needsYouRows()).toHaveLength(4);
    expect(screen.queryByRole("region", { name: "Arrived this week" })).toBeNull();
  });
});

describe("Home's title", () => {
  const EMPTY = { past: [], next: [], after: [] };
  const failed = () => apiError(500, "internal", "The read failed.");

  it.each([
    { reads: "answered", served: {}, sees: /^Arrived this week/ },
    {
      reads: "answered with nothing",
      served: { home: arrivedHome({}), calendar: EMPTY },
      sees: "Nothing coming up",
    },
    { reads: "of Home failed", served: { home: failed }, sees: "Couldn't load what needs you" },
    {
      reads: "of the calendar failed",
      served: { calendar: { ...EMPTY, next: failed } },
      sees: "The read failed.",
    },
  ])("has no line under it while its reads $reads", async ({ served, sees }) => {
    stubDesktop();
    serveHome(served);
    renderHome();

    expect(await screen.findByText(sees)).toBeInTheDocument();
    const header = screen.getByRole("heading", { level: 1, name: "Home" }).closest("header");
    const initial = "O";
    expect(header).toHaveTextContent(new RegExp(`^Home${initial}Calendar feed$`));
  });
});

describe("Home's order", () => {
  it("leads with what arrived on the computer, then what is coming, beside the rest", async () => {
    stubDesktop();
    serveHome();
    renderHome();

    const inOrder = [
      await arrivedCard(),
      await nextWeeks(),
      await screen.findByRole("region", { name: "Needs you 4" }),
      await libraryPanel(),
    ];
    expect(within(screen.getByRole("main")).getAllByRole("region")).toEqual(inOrder);
  });

  it("puts what needs the operator first on the phone", async () => {
    serveHome();
    renderHome();

    const need = await screen.findByRole("button", { name: "4 need you" });
    const card = await arrivedCard();
    const region = await nextWeeks();
    const inOrder = [card, region, await libraryPanel()];
    expect(within(screen.getByRole("main")).getAllByRole("region")).toEqual(inOrder);
    expect(need.compareDocumentPosition(card)).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
    const chips = within(region).getByRole("radiogroup", { name: "Show" });
    const [heading, day] = within(region).getAllByRole("heading");
    expect(heading).toHaveTextContent(/^Next 4 weeks$/);
    expect(day).toHaveTextContent("TodayWed 11 Nov");
    expect(day?.compareDocumentPosition(chips)).toBe(Node.DOCUMENT_POSITION_PRECEDING);
  });
});

describe("The old Upcoming path", () => {
  it("opens Home, keeping its lens and its anchor", async () => {
    stubDesktop();
    serveHome();
    renderHome("/admin/upcoming?lens=movies#x");

    await waitFor(() =>
      expect(screen.getByTestId("location")).toHaveTextContent(/^\/admin\?lens=movies#x$/),
    );
    expect(await screen.findByRole("heading", { level: 1, name: "Home" })).toBeInTheDocument();
    const chips = await screen.findByRole("radiogroup", { name: "Show" });
    expect(within(chips).getByRole("radio", { name: /Movies/ })).toHaveAttribute(
      "aria-checked",
      "true",
    );
    const region = await nextWeeks();
    await waitFor(() =>
      expect(
        within(region)
          .getAllByRole("link")
          .map((l) => l.getAttribute("href")),
      ).toEqual(["/admin/movies/22", "/admin/movies/23", "/admin/movies/24", "/admin/movies/25"]),
    );
  });
});

describe("Home's list on the phone", () => {
  it("shows the state of a missing row alone, a coming row in two lines", async () => {
    serveHome();
    renderHome();

    const tulsaKing = await within(await nextWeeks()).findByRole("link", { name: /^Tulsa King/ });
    expect(tulsaKing).toHaveTextContent(/^Tulsa KingS4E5 · Dinosaurs · Paramount\+$/);
    const southPark = await within(await nextWeeks()).findByRole("link", { name: /^South Park/ });
    expect(southPark).toHaveTextContent(/Missing · aired today$/);
  });

  it("lists the next 7 days, then the rest of the 4 weeks, then the 4 weeks after", async () => {
    serveHome();
    const user = userEvent.setup();
    renderHome();

    const region = await nextWeeks();
    await waitFor(() =>
      expect(
        within(region)
          .getAllByRole("heading", { level: 3 })
          .map((h) => h.textContent),
      ).toEqual(["TodayWed 11 Nov", "Fri 13 Nov", "Tue 17 Nov"]),
    );
    expect(within(region).queryByRole("button", { name: /4 weeks after/ })).toBeNull();

    await user.click(
      within(region).getByRole("button", { name: /^Show the rest of the 4 weeks · \d+ releases$/ }),
    );

    expect(within(region).getAllByRole("heading", { level: 3 })).toHaveLength(9);
    await user.click(
      within(region).getByRole("button", { name: "Show the 4 weeks after · 4 releases" }),
    );
    expect(within(region).getAllByRole("heading", { level: 3 })).toHaveLength(12);
  });

  it("keeps search on the title row and ends with the panel and feed", async () => {
    serveHome();
    renderHome();

    await screen.findByRole("heading", { level: 1, name: "Home" });
    const main = screen.getByRole("main");
    expect(within(main).getByRole("button", { name: "Open search" })).toBeInTheDocument();
    expect(within(main).getByRole("link", { name: "Settings" })).toHaveAttribute(
      "href",
      "/admin/settings",
    );
    expect(await arrivedCard()).toBeInTheDocument();
    expect(
      await screen.findByRole("button", { name: "Find releases: South Park" }),
    ).toBeInTheDocument();
    expect(await within(await libraryPanel()).findByText("12 movies wanted")).toBeInTheDocument();
    expect(await screen.findByRole("button", { name: "Calendar feed" })).toBeInTheDocument();
    const tabs = screen.getByRole("navigation", { name: "Tabs" });
    expect(within(tabs).getByRole("link", { name: /^Home/ })).toHaveTextContent(/^Home$/);
  });
});
