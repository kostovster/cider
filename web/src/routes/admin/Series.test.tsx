import { createElement, Fragment } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Toaster } from "sonner";

import type { SeriesView } from "@/lib/api";
import { serveList } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { makeSeriesListMockup, makeSeriesView } from "@/test/fixtures";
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
      "Missing 4",
      "Downloading 0",
      "Monitored 16",
      "Unmonitored 27",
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

  it("draws the desktop table next airing first, with the episodes with files and a missing chip", async () => {
    stubDesktop();
    serveSeries();
    renderSeries();
    await screen.findByText("MobLand");

    const rows = bodyRows();
    expect(rows.slice(0, 2)).toEqual([
      ["MobLandParamount+ · 2 seasons", "3 missing", "4 of 20", expect.stringMatching(/ · S2E9$/)],
      [
        "Tulsa KingParamount+ · 4 seasons",
        "2 missing",
        "31 of 38",
        expect.stringMatching(/ · S4E5$/),
      ],
    ]);
    const andor = rows.find((row) => row[0]?.startsWith("Andor"));
    expect(andor).toEqual(["AndorDisney+ · 2 seasons", "Available", "24 of 24", "Ended"]);
    const ahsoka = rows.find((row) => row[0]?.startsWith("Ahsoka"));
    expect(ahsoka?.[3]).toBe("None announced");
    expect(
      within(screen.getByRole("table")).getByRole("columnheader", { name: /Next airing/ }),
    ).toBeInTheDocument();
  });

  it("puts the next airing first on a phone row, else the episodes with files", async () => {
    serveSeries();
    renderSeries();

    const mobland = await screen.findByRole("link", { name: /MobLand/ });
    expect(within(mobland).getByText(/^S2E9 · \w{3} \d{1,2} \w{3}/)).toBeInTheDocument();
    expect(within(mobland).getByText("3 missing")).toHaveClass("text-status-missing");
    const ahsoka = screen.getByRole("link", { name: /Ahsoka/ });
    expect(within(ahsoka).getByText("Disney+ · 8 of 16 episodes")).toBeInTheDocument();
    const severance = screen.getByRole("link", { name: /Breaking Bad/ });
    expect(within(severance).getByText("Unmonitored")).toBeInTheDocument();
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
