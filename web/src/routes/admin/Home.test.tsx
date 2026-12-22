import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";

import {
  apiError,
  makeHomeMockup,
  makeHomeView,
  makeReleaseSearch,
  makeUpcomingMockup,
} from "@/test/fixtures";
import {
  homeToday,
  libraryPanel,
  needsYouRows,
  nextWeeks,
  renderHome,
  serveHome,
} from "@/test/home";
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

describe("Home's list", () => {
  it("leads with the next 4 weeks by day, the last 7 days folded above them", async () => {
    stubDesktop();
    const { asked } = serveHome();
    const user = userEvent.setup();
    renderHome();

    expect(await screen.findByRole("heading", { level: 1, name: "Home" })).toBeInTheDocument();
    expect(
      await screen.findByText("30 releases in the next 4 weeks · 3 arrived this week"),
    ).toBeInTheDocument();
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
    expect(
      within(region).getByText("cider already searches for it, last searched today"),
    ).toHaveClass("text-status-missing");
    const fold = screen.getByRole("button", { name: /Last 7 days/ });
    expect(fold).toHaveAttribute("aria-expanded", "false");
    expect(fold).toHaveTextContent("3 episodes arrived · 1 movie reached cinemas");
    await user.click(fold);
    const past = screen.getByRole("region", { name: "Last 7 days" });
    expect(
      within(past)
        .getAllByRole("heading", { level: 3 })
        .map((h) => h.textContent),
    ).toEqual(["Fri 6 Nov", "Tue 10 Nov"]);
    expect(within(past).getByText("1.8 GB")).toBeInTheDocument();
    expect(new Set(asked)).toEqual(new Set(["past", "next", "after"]));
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
    expect(screen.getByRole("button", { name: /Last 7 days/ })).toHaveTextContent(
      "1 movie reached cinemas",
    );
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
        .find((item) => line.test(item.textContent ?? ""));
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
    serveHome();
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
    expect(await screen.findByRole("button", { name: /Last 7 days/ })).toBeInTheDocument();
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
    expect(screen.queryByRole("button", { name: /Last 7 days/ })).not.toBeInTheDocument();
    expect(await within(await nextWeeks()).findByText("Wildwood")).toBeInTheDocument();
  });

  it("says when nothing comes out in the next 4 weeks", async () => {
    stubDesktop();
    serveHome({ calendar: { past: [], next: [], after: [] } });
    renderHome();

    const region = await nextWeeks();
    expect(await within(region).findByText("Nothing in the next 4 weeks.")).toBeInTheDocument();
    expect(screen.getByText("0 releases in the next 4 weeks")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /Last 7 days/ })).not.toBeInTheDocument();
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
    expect(screen.queryByRole("region", { name: "The next 4 weeks" })).toBeNull();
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
  it("reads the drawn short lines: the last 7 days, and a missing row's state", async () => {
    serveHome();
    renderHome();

    const fold = await screen.findByRole("button", { name: /Last 7 days/ });
    expect(fold).toHaveTextContent(/^Last 7 days3 episodes arrived · 1 movie$/);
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

  it("keeps search on the title row, folds the last 7 days and ends with the panel and feed", async () => {
    serveHome();
    const user = userEvent.setup();
    renderHome();

    await screen.findByRole("heading", { level: 1, name: "Home" });
    const main = screen.getByRole("main");
    expect(within(main).getByRole("button", { name: "Open search" })).toBeInTheDocument();
    expect(within(main).getByRole("link", { name: "Settings" })).toHaveAttribute(
      "href",
      "/admin/settings",
    );
    const fold = await screen.findByRole("button", { name: /Last 7 days/ });
    expect(fold).toHaveAttribute("aria-expanded", "false");
    await user.click(fold);
    expect(screen.getByText("Fri 6 Nov")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Find releases: South Park" })).toBeInTheDocument();
    expect(await within(await libraryPanel()).findByText("12 movies wanted")).toBeInTheDocument();
    expect(await screen.findByRole("button", { name: "Calendar feed" })).toBeInTheDocument();
    const tabs = screen.getByRole("navigation", { name: "Tabs" });
    expect(within(tabs).getByRole("link", { name: /^Home/ })).toHaveTextContent(/^Home$/);
  });
});
