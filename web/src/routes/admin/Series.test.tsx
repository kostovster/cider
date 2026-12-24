import { createElement, Fragment } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Toaster } from "sonner";

import type { SeriesView } from "@/lib/api";
import { serveList } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { makeSeriesView } from "@/test/fixtures";
import { makeSeriesListMockup } from "@/test/mockups/series";
import { cellTexts, chipNames, inPageOrder, stubDesktop } from "@/test/music";
import { Where } from "@/test/where";
import { Series } from "@/routes/admin/Series";

const NOW = new Date();
const MOCKUP = makeSeriesListMockup(NOW);

function serveSeries(body: SeriesView[] = MOCKUP): string[] {
  return serveList("/api/series", body);
}

function renderSeries(entry = "/admin/series") {
  return renderWithProviders(
    createElement(
      Fragment,
      null,
      createElement(Series),
      createElement(Where),
      createElement(Toaster),
    ),
    [entry],
  );
}

function bodyRows(): string[][] {
  return within(screen.getByRole("table")).getAllByRole("row").slice(1).map(cellTexts);
}

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("Series list", () => {
  it("counts every lens from one load, as the mockup draws", async () => {
    serveSeries();
    renderSeries();

    await screen.findByText("MobLand");
    expect(chipNames()).toEqual([
      "All 43",
      "On disk 41",
      "Missing 4",
      "Downloading 0",
      "Monitored 16",
      "Not monitored 27",
    ]);
  });

  it("says how many series miss episodes and how many have episodes coming", async () => {
    stubDesktop();
    serveSeries();
    renderSeries();

    expect(
      await screen.findByText("4 series missing episodes · 8 with episodes coming"),
    ).toBeInTheDocument();
    expect(screen.getByRole("heading", { level: 1, name: "Series" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Add series" })).toBeInTheDocument();
  });

  it("draws the desktop table next airing first, what is missing under the title", async () => {
    stubDesktop();
    serveSeries();
    renderSeries();
    await screen.findByText("MobLand");

    expect(
      within(screen.getByRole("table"))
        .getAllByRole("columnheader")
        .map((head) => head.textContent),
    ).toEqual(["Series", "Status", "Next airing"]);
    const rows = bodyRows();
    expect(rows.slice(0, 2)).toEqual([
      [
        "MobLandParamount+ · 2 seasons · 3 missing",
        "4 of 20 episodes",
        expect.stringMatching(/ · S2E9$/),
      ],
      [
        "Tulsa KingParamount+ · 4 seasons · 2 missing",
        "31 of 38 episodes",
        expect.stringMatching(/ · S4E5$/),
      ],
    ]);
    const andor = rows.find((row) => row[0]?.startsWith("Andor"));
    expect(andor).toEqual(["AndorDisney+ · 2 seasons", "Complete", "Ended"]);
    const ahsoka = rows.find((row) => row[0]?.startsWith("Ahsoka"));
    expect(ahsoka?.[2]).toBe("None announced");
    expect(
      within(screen.getByRole("row", { name: /^MobLand/ })).getByText("3 missing"),
    ).toHaveClass("text-status-missing");
  });

  it.each([
    ["Cartoon Network", 10],
    ["Paramount+ with Showtime", 3],
  ])("cuts the network %s in a narrow table, never the season count", async (network, seasons) => {
    stubDesktop();
    serveSeries([makeSeriesView({ title: "Long", network, season_count: seasons })]);
    renderSeries();

    expect(await screen.findByText(network)).toHaveClass("truncate");
    expect(screen.getByText(`${seasons} seasons`)).toHaveClass("shrink-0");
  });

  it("puts the next airing first on a phone row, else the network, else the seasons", async () => {
    serveSeries([...MOCKUP, makeSeriesView({ id: 900, title: "Nameless", network: null })]);
    renderSeries();

    const mobland = await screen.findByRole("link", { name: /MobLand/ });
    expect(mobland).toHaveTextContent(/S2E9 · \w{3} \d{1,2} \w{3} · 3 missing$/);
    expect(mobland).toHaveTextContent(/^MobLand4 of 20 episodes/);
    expect(within(mobland).getByText("3 missing")).toHaveClass("text-status-missing");
    expect(screen.getByRole("link", { name: /Ahsoka/ })).toHaveTextContent(
      /^Ahsoka8 of 16 episodesDisney\+ · 3 missing$/,
    );
    expect(screen.getByRole("link", { name: /Nameless/ })).toHaveTextContent(
      /^NamelessNo episodes yet1 season$/,
    );
  });

  it.each([
    ["phone", () => {}, /Netflix · Not monitored$/],
    ["desktop", stubDesktop, /Netflix · 1 season · Not monitored$/],
  ] as const)(
    "says what is on disk in the chip and Not monitored under the title on the %s",
    async (layout, stubLayout, line) => {
      stubLayout();
      serveSeries();
      renderSeries();

      const title = await screen.findByText("Breaking Bad");
      const row = title.closest(layout === "phone" ? "a" : "tr") ?? document.body;
      const titled = layout === "phone" ? "link" : "cell";
      expect(screen.getByRole(titled, { name: /^Breaking Bad/ })).toHaveTextContent(line);
      expect(within(row).getByText("Complete")).toHaveClass("text-status-available");
    },
  );

  it("keeps the series on disk under On disk", async () => {
    serveSeries();
    renderSeries();
    await screen.findByText("MobLand");

    await userEvent.click(screen.getByRole("radio", { name: /^On disk/ }));

    expect(screen.getByTestId("where")).toHaveTextContent("?lens=on-disk REPLACE");
    expect(screen.getByText("Breaking Bad")).toBeInTheDocument();
    expect(screen.queryByText("Neuromancer")).toBeNull();
  });

  it("orders by next airing, the series with nothing announced after, by title", async () => {
    serveSeries();
    renderSeries();
    await screen.findByText("MobLand");

    expect(inPageOrder(["Neuromancer", "MobLand", "Ahsoka", "The Rookie", "Andor"])).toEqual([
      "MobLand",
      "The Rookie",
      "Neuromancer",
      "Ahsoka",
      "Andor",
    ]);
  });

  it.each([
    ["phone", () => {}],
    ["desktop", stubDesktop],
  ] as const)(
    "says an announced season has no date and sorts it after the dated ones on the %s",
    async (_layout, stubLayout) => {
      stubLayout();
      serveSeries([
        makeSeriesView({ id: 1, title: "Another Show" }),
        makeSeriesView({ id: 2, title: "Strange New Worlds", announced_season: 5 }),
        makeSeriesView({ id: 3, title: "MobLand", announced_season: 3 }),
        makeSeriesView({
          id: 4,
          title: "The Rookie",
          next_airing: { at: NOW.toISOString(), season_number: 8, episode_number: 1 },
          announced_season: 9,
        }),
      ]);
      renderSeries();

      expect(await screen.findByText("Season 5, no date")).toBeInTheDocument();
      expect(screen.getByText("Season 3, no date")).toBeInTheDocument();
      expect(screen.queryByText("Season 9, no date")).toBeNull();
      expect(inPageOrder(["Another Show", "Strange New Worlds", "MobLand", "The Rookie"])).toEqual([
        "The Rookie",
        "MobLand",
        "Strange New Worlds",
        "Another Show",
      ]);
    },
  );

  it("sorts by title from the sort menu, replacing the URL", async () => {
    serveSeries();
    renderSeries();
    await screen.findByText("MobLand");

    await userEvent.click(screen.getByRole("button", { name: "Sort: Next airing" }));
    await userEvent.click(screen.getByRole("menuitem", { name: /Title/ }));

    expect(screen.getByTestId("where")).toHaveTextContent("?sort=title REPLACE");
    expect(inPageOrder(["MobLand", "Ahsoka", "Andor"])).toEqual(["Ahsoka", "Andor", "MobLand"]);
  });

  it("keeps the missing series under the Missing lens", async () => {
    serveSeries();
    renderSeries();
    await screen.findByText("MobLand");

    await userEvent.click(screen.getByRole("radio", { name: /^Missing/ }));

    expect(screen.getByTestId("where")).toHaveTextContent("?lens=missing REPLACE");
    const titles = within(screen.getByRole("list", { name: "Series" }))
      .getAllByRole("link")
      .map((link) => within(link).getAllByText(/./)[0]?.textContent);
    expect(titles).toEqual(["MobLand", "Tulsa King", "South Park", "Ahsoka"]);
  });

  it("loads the list once, unfiltered, and searches with no request and no history entry per keystroke", async () => {
    const requests = serveSeries();
    renderSeries();
    await screen.findByText("MobLand");

    await userEvent.type(screen.getByRole("searchbox", { name: "Search series" }), "tul");

    expect(screen.getByText("Tulsa King")).toBeInTheDocument();
    expect(screen.queryByText("MobLand")).toBeNull();
    expect(requests).toEqual([""]);
    expect(screen.getByTestId("where")).toHaveTextContent("?q=tul REPLACE");
  });

  it("lists every series, with no load-more cap", async () => {
    const many = Array.from({ length: 150 }, (_, i) =>
      makeSeriesView({ id: i + 1, title: `Series ${String(i + 1).padStart(3, "0")}` }),
    );
    serveSeries(many);
    renderSeries("/admin/series?sort=title");
    await screen.findByText("Series 001");

    expect(screen.getByText("Series 150")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Load more" })).toBeNull();
  });
});
