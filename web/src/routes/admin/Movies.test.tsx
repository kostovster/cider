import { afterEach, describe, expect, it, vi } from "vitest";
import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { Toaster } from "sonner";

import type { MovieView } from "@/lib/api";
import { formatDayMonth } from "@/lib/format";
import { server, serveList } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { apiError, makeMovie, makeSearchMissingView as tally } from "@/test/fixtures";
import { makeMoviesMockup } from "@/test/mockups/movies";
import { cellTexts, chipNames, htmlElement, stubDesktop, stubWidth } from "@/test/music";
import { Where } from "@/test/where";
import { Movies } from "@/routes/admin/Movies";

const NOW = new Date();
const MOCKUP = makeMoviesMockup(NOW);
const IN_CINEMAS_SINCE = new Date(NOW.getTime() - 4 * 86_400_000).toISOString();

const DUNE_THREE = makeMovie({
  id: 90,
  title: "Dune: Part Three",
  year: 2026,
  only_in_cinemas_since: IN_CINEMAS_SINCE,
});

function movieNamed(title: string): MovieView {
  const movie = MOCKUP.find((m) => m.title === title);
  if (movie === undefined) {
    throw new Error(`no mockup movie ${title}`);
  }
  return movie;
}

function opensOn(title: string): string {
  return formatDayMonth(movieNamed(title).release_gate?.opens_at ?? "");
}

function serveMovies(movies: MovieView[] = MOCKUP): string[] {
  return serveList("/api/movies", movies);
}

function renderMovies(entry = "/admin/movies") {
  return renderWithProviders(
    <>
      <Movies />
      <Where />
      <Toaster />
    </>,
    [entry],
  );
}

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("Movies list", () => {
  it("counts every lens from one load, as the mockup draws", async () => {
    const loads = serveMovies();
    renderMovies();

    await screen.findByText("Wild Horse Nine");
    expect(chipNames()).toEqual([
      "All 23",
      "Missing 12",
      "Downloading 0",
      "Monitored 22",
      "Not monitored 1",
    ]);
    expect(loads).toEqual([""]);
  });

  it.each([
    ["Every monitored movie has a file", { found: 0, inCinemas: 0, notOut: 0 }],
    ["2 monitored movies have no file", { found: 2, inCinemas: 0, notOut: 0 }],
    [
      "8 monitored movies have no file · 5 in cinemas · 3 not out yet",
      { found: 0, inCinemas: 5, notOut: 3 },
    ],
    ["1 monitored movie has no file · 1 in cinemas", { found: 0, inCinemas: 1, notOut: 0 }],
  ])("says %j", async (subtitle, { found, inCinemas, notOut }) => {
    stubDesktop();
    const views: Partial<MovieView>[] = [
      ...Array.from({ length: found }, () => ({})),
      ...Array.from({ length: inCinemas }, () => ({ only_in_cinemas_since: IN_CINEMAS_SINCE })),
      ...Array.from({ length: notOut }, () => ({ state: "upcoming" as const })),
      { only_in_cinemas_since: IN_CINEMAS_SINCE, monitored: false },
      { state: "available" },
    ];
    serveMovies(views.map((view, i) => makeMovie({ id: i + 1, ...view })));
    renderMovies();

    expect(await screen.findByText(subtitle)).toBeInTheDocument();
    expect(screen.getByRole("heading", { level: 1, name: "Movies" })).toBeInTheDocument();
  });

  it("lists the desktop movies as a table with Movie, Status, File, Size and Added", async () => {
    stubDesktop();
    serveMovies();
    renderMovies();

    const table = await screen.findByRole("table");
    const head = within(table)
      .getAllByRole("columnheader")
      .map((cell) => cell.textContent);
    expect(head).toEqual(["Movie", "Status", "File", "Size", "Added"]);
    const rows = within(table).getAllByRole("row").slice(1);
    const added = (title: string) => formatDayMonth(movieNamed(title).added_at);
    expect(rows.slice(0, 3).map(cellTexts)).toEqual([
      [
        "Wild Horse Nine2026",
        "Upcoming",
        `Digital release ${opensOn("Wild Horse Nine")}`,
        "None",
        added("Wild Horse Nine"),
      ],
      [
        "Ali G: Who Iz I?2026 · Not monitored",
        "Available",
        "WEB-DL 1080p",
        "2.4 GB",
        added("Ali G: Who Iz I?"),
      ],
      [
        "Harry Potter and the Deathly Hallows: Part 22011",
        "Available",
        "Blu-ray 1080p",
        "9.8 GB",
        added("Harry Potter and the Deathly Hallows: Part 2"),
      ],
    ]);
    const wildwood = within(table).getByRole("link", { name: "Wildwood" }).closest("tr");
    expect(cellTexts(htmlElement(wildwood)).slice(1, 4)).toEqual([
      "Missing",
      "Nothing found 10:12",
      "None",
    ]);
  });

  it("drops Added below xl, every Missing lens row spanning the four columns left", async () => {
    stubWidth(1024);
    serveMovies();
    renderMovies("/admin/movies?lens=missing");

    const table = await screen.findByRole("table");
    const head = within(table)
      .getAllByRole("columnheader")
      .map((cell) => cell.textContent);
    expect(head).toEqual(["Movie", "Status", "File", "Size"]);
    const group = within(table).getByRole("cell", { name: /^Nothing found ?\d+$/ });
    expect(group.getAttribute("colspan")).toBe("4");
    const spans = within(table)
      .getAllByRole("row")
      .slice(1)
      .map((row) =>
        within(row)
          .getAllByRole("cell")
          .reduce((sum, cell) => sum + Number(cell.getAttribute("colspan") ?? 1), 0),
      );
    expect(new Set(spans)).toEqual(new Set([4]));
  });

  it("never dates a missing movie's last outcome before that outcome was recorded", async () => {
    stubDesktop();
    // The loop last searched three days ago; the row's Search (search-missing, which
    // stamps nothing) found every release blocklisted an hour ago.
    const loopSearched = new Date(NOW.getTime() - 3 * 86_400_000).toISOString();
    const movie = makeMovie({
      id: 5,
      title: "Klara and the Sun",
      state: "missing",
      monitored: true,
      last_search_at: loopSearched,
      last_outcome: {
        since: new Date(NOW.getTime() - 3_600_000).toISOString(),
        season_pack: false,
        result: { reason: "all_blocklisted", candidates: 2 },
      },
    });
    server.use(http.get("/api/movies", () => HttpResponse.json([movie])));
    renderWithProviders(<Movies />, ["/admin/movies"]);

    const table = await screen.findByRole("table");
    const row = within(table).getByRole("link", { name: "Klara and the Sun" }).closest("tr");
    const file = cellTexts(htmlElement(row))[2] ?? "";
    expect(file).not.toContain(formatDayMonth(loopSearched));
  });

  it("says a missing movie's next search comes soon once its time has passed", async () => {
    const passed = new Date(NOW.getTime() - 4 * 86_400_000).toISOString();
    const missing = { state: "missing", monitored: true, next_search_at: passed } as const;
    serveMovies([
      makeMovie({ ...missing, id: 5, title: "Dune", search_tier: "regular" }),
      makeMovie({ ...missing, id: 6, title: "Tenet", search_tier: "daily" }),
    ]);
    renderMovies("/admin/movies?lens=missing");

    expect(await screen.findByRole("link", { name: /Dune/ })).toHaveTextContent(
      /^DuneNext search soon$/,
    );
    expect(screen.getByRole("link", { name: /Tenet/ })).toHaveTextContent(
      /^TenetSearched daily · next search soon$/,
    );
  });

  it("turns a next search into soon on an open list as its minute comes, with nothing sent", async () => {
    vi.useFakeTimers({
      toFake: ["Date", "setTimeout", "clearTimeout"],
      shouldAdvanceTime: true,
      now: new Date(NOW).setHours(14, 11, 30, 0),
    });
    serveMovies();
    renderMovies("/admin/movies?lens=missing");
    const wildwood = await screen.findByRole("link", { name: /Wildwood/ });
    const before = wildwood.textContent;

    act(() => {
      vi.advanceTimersByTime(30_000);
    });

    expect([before, wildwood.textContent]).toEqual([
      "WildwoodNext search 14:12",
      "WildwoodNext search soon",
    ]);
  });

  it("says when a missing movie was searched while nothing says how that ended", async () => {
    stubDesktop();
    const searched = new Date(NOW.getTime() - 3 * 86_400_000).toISOString();
    const missing = { state: "missing", monitored: true, last_outcome: null } as const;
    serveMovies([
      makeMovie({ ...missing, id: 5, title: "Dune", last_search_at: searched }),
      makeMovie({ ...missing, id: 6, title: "Tenet", last_search_at: null }),
    ]);
    renderMovies("/admin/movies");

    const table = await screen.findByRole("table");
    const fileOf = (title: string) =>
      cellTexts(htmlElement(within(table).getByRole("link", { name: title }).closest("tr")))[2];
    expect(fileOf("Dune")).toBe(`Searched ${formatDayMonth(searched)}`);
    expect(fileOf("Tenet")).toBe("Not searched yet");
  });

  it("groups the phone Missing lens as Nothing found, Waiting for a home release and Not out yet", async () => {
    // Ahead of Wildwood's next search at 14:12.
    vi.useFakeTimers({ toFake: ["Date"], now: new Date(NOW).setHours(11, 0) });
    serveMovies([...MOCKUP, DUNE_THREE]);
    renderMovies("/admin/movies?lens=missing");

    const found = await screen.findByRole("region", { name: "Nothing found" });
    const waiting = screen.getByRole("region", { name: "Waiting for a home release" });
    const notOut = screen.getByRole("region", { name: "Not out yet" });
    expect(screen.getAllByRole("heading", { level: 2 }).map((h) => h.textContent)).toEqual([
      "Nothing found4",
      "Waiting for a home release1",
      "Not out yet8",
    ]);

    // The heading names their state, so the search time has the whole line.
    const wildwood = within(found).getByRole("link", { name: /Wildwood/ });
    expect(wildwood).toHaveTextContent(/^WildwoodNext search 14:12$/);
    const supergirl = within(found).getByRole("link", { name: /Supergirl/ });
    expect(supergirl).toHaveTextContent(/^SupergirlSearched daily · next tomorrow 06:00$/);
    expect(within(found).getByRole("button", { name: "Search: Wildwood" })).toHaveClass("size-11");

    const dune = within(waiting).getByRole("link", { name: /Dune: Part Three/ });
    expect(dune).toHaveTextContent(
      `Dune: Part ThreeIn cinemas since ${formatDayMonth(IN_CINEMAS_SINCE)}`,
    );
    expect(within(dune).getByText("In cinemas")).toHaveClass("text-status-upcoming");
    expect(within(waiting).queryByRole("button")).toBeNull();

    const horse = within(notOut).getByRole("link", { name: /Wild Horse Nine/ });
    expect(horse).toHaveTextContent("2026 · Digital release");
    expect(within(horse).getByText(opensOn("Wild Horse Nine"))).toHaveClass("text-status-upcoming");
    const primetime = within(notOut).getByRole("link", { name: /Primetime/ });
    expect(primetime).toHaveTextContent(`Primetime${opensOn("Primetime")}2026 · In cinemas`);
    const backrooms = within(notOut).getByRole("link", { name: /Backrooms/ });
    expect(within(backrooms).getByText("No date")).toHaveClass("text-muted-foreground");
  });

  it("groups the desktop Missing lens the same, the cinema words over Status and File", async () => {
    stubDesktop();
    serveMovies([...MOCKUP, DUNE_THREE]);
    renderMovies("/admin/movies?lens=missing");

    const table = await screen.findByRole("table");
    const groups = within(table)
      .getAllByRole("cell")
      .filter((cell) => cell.hasAttribute("colspan"));
    expect(groups.map((cell) => cell.textContent)).toEqual([
      "Nothing found4",
      "Waiting for a home release1",
      "Not out yet8",
    ]);
    const dune = within(table).getByRole("link", { name: "Dune: Part Three" }).closest("tr");
    expect(cellTexts(htmlElement(dune)).slice(1, 4)).toEqual([
      "In cinemas",
      `Since ${formatDayMonth(IN_CINEMAS_SINCE)}`,
      "None",
    ]);
  });

  it("names a missing movie's state on its title's line where no heading does", async () => {
    serveMovies([movieNamed("Supergirl"), { ...DUNE_THREE, monitored: false }]);
    renderMovies();

    const supergirl = await screen.findByRole("link", { name: /Supergirl/ });
    expect(supergirl).toHaveTextContent(/^SupergirlMissingSearched daily · next tomorrow 06:00$/);
    expect(within(supergirl).getByText("Missing")).toHaveClass("text-status-missing");
    expect(screen.getByRole("link", { name: /Dune: Part Three/ })).toHaveTextContent(
      /^Dune: Part ThreeIn cinemas since .+ · Not monitored$/,
    );
  });

  it("searches with no new request and no history entry per keystroke", async () => {
    const loads = serveMovies();
    renderMovies();
    await waitFor(() => expect(loads).toEqual([""]));

    await userEvent.type(await screen.findByPlaceholderText(/movies/i), "wild");

    expect(loads).toEqual([""]);
    expect(screen.getByTestId("where")).toHaveTextContent("?q=wild REPLACE");
    expect(screen.queryByText("Klara and the Sun")).toBeNull();
    expect(screen.getByText("Wildwood")).toBeInTheDocument();
  });

  it("filters by lens on the client, replacing the URL", async () => {
    const loads = serveMovies();
    renderMovies();
    await screen.findByText("Wild Horse Nine");

    await userEvent.click(screen.getByRole("radio", { name: /^Not monitored/ }));

    expect(screen.getByTestId("where")).toHaveTextContent("?lens=unmonitored REPLACE");
    expect(screen.getByText("Ali G: Who Iz I?")).toBeInTheDocument();
    expect(screen.queryByText("Wildwood")).toBeNull();
    expect(loads).toEqual([""]);
  });

  it("runs a missing movie's search from its row and confirms it in a toast", async () => {
    const id = movieNamed("Klara and the Sun").id;
    serveMovies();
    server.use(
      http.post(`/api/movies/${id}/search-missing`, () => HttpResponse.json(tally({ grabbed: 1 }))),
    );
    renderMovies("/admin/movies?lens=missing");

    await userEvent.click(await screen.findByRole("button", { name: "Search: Klara and the Sun" }));

    expect(await screen.findByText("Downloading “Klara and the Sun”")).toBeInTheDocument();
  });

  it("shows a failed row search under its row, not in a toast", async () => {
    const id = movieNamed("Klara and the Sun").id;
    serveMovies();
    server.use(
      http.post(`/api/movies/${id}/search-missing`, () =>
        apiError(503, "unavailable", "No indexer is enabled."),
      ),
    );
    renderMovies("/admin/movies?lens=missing");

    await userEvent.click(await screen.findByRole("button", { name: "Search: Klara and the Sun" }));

    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("No indexer is enabled.");
    expect(alert.closest("li")).toHaveTextContent("Klara and the Sun");
  });

  it("changes the sort from its menu, replacing the URL", async () => {
    stubDesktop();
    serveMovies();
    renderMovies();
    await screen.findByRole("table");

    await userEvent.click(screen.getByRole("button", { name: "Sort: Added" }));
    await userEvent.click(screen.getByRole("menuitem", { name: "Title" }));

    expect(screen.getByTestId("where")).toHaveTextContent("?sort=title REPLACE");
    const first = within(screen.getByRole("table")).getAllByRole("row")[1];
    expect(first).toHaveTextContent("Ali G: Who Iz I?");
  });

  it("reads a downloading movie with its Downloading chip", async () => {
    serveMovies([makeMovie({ id: 7, title: "Dune", state: "downloading" })]);
    renderMovies();

    expect(await screen.findByText("Downloading")).toBeInTheDocument();
  });
});
