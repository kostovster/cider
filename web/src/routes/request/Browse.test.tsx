import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Route, Routes, useLocation } from "react-router";
import { http, HttpResponse } from "msw";

import { server } from "@/test/server";
import { renderWithProviders, testQueryClient } from "@/test/render";
import { apiError, makeMeResponse, makeMovieCard, makeSeriesCard } from "@/test/fixtures";
import { makePortalTrendingMovies, makePortalTrendingSeries } from "@/test/mockups/portal";
import type { MeResponse, MovieCardView } from "@/lib/requestApi";
import { requestKeys } from "@/lib/requestQueryKeys";
import { Browse } from "@/routes/request/Browse";
import { classesOf, expectText, surfaceOf } from "@/test/contrast";

function Where() {
  const location = useLocation();
  return <output aria-label="location">{`${location.pathname}${location.search}`}</output>;
}

function renderBrowse(at = "/request/browse", queryClient = testQueryClient()) {
  return renderWithProviders(
    <Routes>
      <Route
        path="/request/browse"
        element={
          <>
            <Browse />
            <Where />
          </>
        }
      />
      <Route path="/request/browse/movies/:tmdbId" element={<div>Movie detail</div>} />
      <Route path="/request/browse/series/:tvdbId" element={<div>Series detail</div>} />
    </Routes>,
    [at],
    { queryClient },
  );
}

function trending() {
  const calls = { movies: [] as string[], series: [] as string[] };
  server.use(
    http.get("/api/request/browse/movies", ({ request }) => {
      calls.movies.push(new URL(request.url).searchParams.get("q") ?? "");
      return HttpResponse.json(makePortalTrendingMovies());
    }),
    http.get("/api/request/browse/series", ({ request }) => {
      calls.series.push(new URL(request.url).searchParams.get("q") ?? "");
      return HttpResponse.json(makePortalTrendingSeries());
    }),
  );
  return calls;
}

const cards = () => within(screen.getByRole("list")).getAllByRole("listitem");
const titles = () => cards().map((card) => card.querySelector("span.truncate")?.textContent);

function signedIn(role: MeResponse["role"]) {
  server.use(http.get("/api/request/me", () => HttpResponse.json(makeMeResponse({ role }))));
}

beforeEach(() => {
  signedIn("user");
});

afterEach(() => {
  vi.useRealTimers();
});

describe("The way back from Browse", () => {
  const off = () => apiError(503, "unavailable", "movie library disabled");

  it("leads an administrator to Requests, above the title", async () => {
    signedIn("admin");
    trending();
    renderBrowse();

    const back = await screen.findByRole("link", { name: "Requests" });
    expect(back).toHaveAttribute("href", "/admin/requests");
    const title = screen.getByRole("heading", { level: 1, name: "Browse" });
    expect(back.compareDocumentPosition(title)).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
  });

  it("is there while requests are not set up", async () => {
    signedIn("admin");
    server.use(
      http.get("/api/request/browse/movies", off),
      http.get("/api/request/browse/series", off),
    );
    renderBrowse();

    expect(await screen.findByText("Requests aren't set up yet")).toBeInTheDocument();
    expect(await screen.findByRole("link", { name: "Requests" })).toBeInTheDocument();
  });

  it("is not there for a member of the household", async () => {
    trending();
    const queryClient = testQueryClient();
    queryClient.setQueryData(requestKeys.me(), makeMeResponse({ role: "user" }));
    renderBrowse("/request/browse", queryClient);

    await waitFor(() => expect(cards()).toHaveLength(12));
    expect(screen.queryByRole("link", { name: "Requests" })).toBeNull();
  });
});

describe("Browse", () => {
  it("shows this week's trending movies and series under All", async () => {
    trending();
    renderBrowse();

    expect(await screen.findByRole("heading", { name: "Trending this week" })).toBeInTheDocument();
    await waitFor(() => expect(cards()).toHaveLength(12));
    expect(titles()).toEqual([
      "Wild Horse Nine",
      "MobLand",
      "Wildwood",
      "Alien: Earth",
      "Ali G: Who Iz I?",
      "The Altruists",
      "Klara and the Sun",
      "The Rookie",
      "Blade Runner 2099",
      "Andor",
      "Tulsa King",
      "Neuromancer",
    ]);
    expect(screen.getByRole("radio", { name: "All" })).toBeChecked();
  });

  it("puts each title's kind and year under it, then its state when it has one", async () => {
    trending();
    renderBrowse();

    await waitFor(() => expect(cards()).toHaveLength(12));
    const linesOf = (title: string) => {
      const card = cards().find((c) => c.textContent.startsWith(title));
      return [
        card?.querySelector("span.truncate + span")?.textContent,
        card?.querySelector('[data-visual-part="status"]')?.textContent,
      ];
    };
    expect(
      ["Wild Horse Nine", "MobLand", "Wildwood", "The Altruists", "The Rookie", "Andor"].map(
        linesOf,
      ),
    ).toEqual([
      ["Movie · 2026", "You requested"],
      ["Series · 2025", "8 of 9 ready"],
      ["Movie · 2026", "Downloading 62%"],
      ["Series · 2026", "Requested"],
      ["Series · 2018", undefined],
      ["Series · 2022", "Downloading 18%"],
    ]);
  });

  it("names the kind alone of a title with no known year", async () => {
    server.use(
      http.get("/api/request/browse/movies", () =>
        HttpResponse.json([makeMovieCard({ title: "Undated", year: null })]),
      ),
      http.get("/api/request/browse/series", () => HttpResponse.json([])),
    );
    renderBrowse();

    await waitFor(() => expect(cards()[0]).toHaveTextContent(/^UndatedMovie$/));
  });

  it("leaves the percent to the bar on a phone card", async () => {
    trending();
    renderBrowse();

    await waitFor(() => expect(cards()).toHaveLength(12));
    const wildwood = cards().find((c) => c.textContent.startsWith("Wildwood"));
    const lines = wildwood?.querySelectorAll('[data-visual-part="status"]') ?? [];
    expect([...lines].map((line) => [line.textContent, line.getAttribute("class")])).toEqual([
      ["Downloading 62%", expect.stringContaining("max-lg:hidden")],
      ["Downloading", expect.stringMatching(/(^| )lg:hidden( |$)/)],
    ]);
  });

  it("draws a progress bar on the poster of a title downloading", async () => {
    trending();
    renderBrowse();

    await waitFor(() => expect(cards()).toHaveLength(12));
    const bars = screen.getAllByRole("progressbar", { name: "Download progress" });
    expect(bars.map((bar) => bar.getAttribute("aria-valuenow"))).toEqual(["62", "18"]);
  });

  it("reads a monitored title with no file as Coming", async () => {
    server.use(
      http.get("/api/request/browse/movies", () =>
        HttpResponse.json([makeMovieCard({ title: "Wanted", state: "in_library" })]),
      ),
      http.get("/api/request/browse/series", () => HttpResponse.json([])),
    );
    renderBrowse();

    expect(await screen.findByText("Coming")).toBeInTheDocument();
  });

  it("shows only movies or only series from the segment, and keeps the choice in the URL", async () => {
    const user = userEvent.setup();
    const calls = trending();
    renderBrowse();
    await waitFor(() => expect(cards()).toHaveLength(12));

    await user.click(screen.getByRole("radio", { name: "Movies" }));
    await waitFor(() => expect(cards()).toHaveLength(4));
    await waitFor(() =>
      expect(screen.getByRole("status", { name: "location" })).toHaveTextContent(
        "/request/browse?kind=movies",
      ),
    );

    await user.click(screen.getByRole("radio", { name: "Series" }));
    await waitFor(() => expect(cards()).toHaveLength(8));
    expect(titles()[0]).toBe("MobLand");
    expect(calls.movies.every((q) => q === "")).toBe(true);
  });

  it("opens a title page from its card", async () => {
    const user = userEvent.setup();
    trending();
    renderBrowse();

    await user.click(await screen.findByRole("link", { name: /The Rookie/ }));
    expect(await screen.findByText("Series detail")).toBeInTheDocument();
  });

  it("lists the title searched for before those that only start with its name", async () => {
    server.use(
      http.get("/api/request/browse/movies", () =>
        HttpResponse.json([
          makeMovieCard({ tmdb_id: 1, title: "Dune: Part Two" }),
          makeMovieCard({ tmdb_id: 2, title: "Jodorowsky’s Dune" }),
          makeMovieCard({ tmdb_id: 3, title: "Dune", year: 2021 }),
        ]),
      ),
      http.get("/api/request/browse/series", () =>
        HttpResponse.json([
          makeSeriesCard({ tvdb_id: 1, title: "Dune: Prophecy" }),
          makeSeriesCard({ tvdb_id: 2, title: "Dune", year: 2000 }),
        ]),
      ),
    );
    renderBrowse("/request/browse?q=dune");

    await waitFor(() => expect(cards()).toHaveLength(5));
    expect(titles()).toEqual([
      "Dune",
      "Dune",
      "Dune: Part Two",
      "Dune: Prophecy",
      "Jodorowsky’s Dune",
    ]);
  });

  it("searches both lists for the debounced term and names the results", async () => {
    // On the real clock a stall between two keys can outlast the debounce and search a prefix.
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime });
    const calls = trending();
    renderBrowse();
    await waitFor(() => expect(cards()).toHaveLength(12));

    await user.type(screen.getByRole("searchbox", { name: "Search movies and series" }), "wild");

    expect(await screen.findByRole("heading", { name: "Results for “wild”" })).toBeInTheDocument();
    expect(calls.movies).toEqual(["", "wild"]);
    expect(calls.series).toEqual(["", "wild"]);
    await waitFor(() =>
      expect(screen.getByRole("status", { name: "location" })).toHaveTextContent(
        "/request/browse?q=wild",
      ),
    );
  });

  it("says when a search matches nothing", async () => {
    server.use(
      http.get("/api/request/browse/movies", () => HttpResponse.json([])),
      http.get("/api/request/browse/series", () => HttpResponse.json([])),
    );
    renderBrowse("/request/browse?q=zzz");

    expect(await screen.findByText("Nothing matched “zzz”.")).toBeInTheDocument();
  });

  it("shows a list that failed in place, with Retry, beside the one that loaded", async () => {
    const user = userEvent.setup();
    let fail = true;
    server.use(
      http.get("/api/request/browse/movies", () => HttpResponse.json(makePortalTrendingMovies())),
      http.get("/api/request/browse/series", () =>
        fail
          ? apiError(502, "upstream", "TMDB timed out")
          : HttpResponse.json(makePortalTrendingSeries()),
      ),
    );
    renderBrowse();

    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("Could not load series");
    expect(cards()).toHaveLength(4);

    fail = false;
    await user.click(within(alert).getByRole("button", { name: "Retry" }));
    await waitFor(() => expect(cards()).toHaveLength(12));
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("says once that requests are not set up while the owner has no TMDB key", async () => {
    const off = () => apiError(503, "unavailable", "movie library disabled");
    server.use(
      http.get("/api/request/browse/movies", off),
      http.get("/api/request/browse/series", off),
    );
    renderBrowse();

    expect(await screen.findByText("Requests aren't set up yet")).toBeInTheDocument();
    expect(screen.getByText("Ask whoever runs cider.")).toBeInTheDocument();
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.queryByRole("searchbox")).toBeNull();
  });

  it("loads posters through the artwork proxy", async () => {
    server.use(
      http.get("/api/request/browse/movies", () =>
        HttpResponse.json([
          makeMovieCard({ poster_url: "https://image.tmdb.org/t/p/original/a.jpg" }),
        ]),
      ),
      http.get("/api/request/browse/series", () => HttpResponse.json([])),
    );
    const { container } = renderBrowse();

    await waitFor(() => expect(container.querySelector("img")).not.toBeNull());
    expect(container.querySelector("img")?.getAttribute("src")).toBe(
      `/api/artwork?url=${encodeURIComponent("https://image.tmdb.org/t/p/w342/a.jpg")}`,
    );
  });
});

describe("Browse polling", () => {
  function counting(movies: () => MovieCardView[]) {
    const count = { movies: 0 };
    server.use(
      http.get("/api/request/browse/movies", () => {
        count.movies += 1;
        return HttpResponse.json(movies());
      }),
      http.get("/api/request/browse/series", () => HttpResponse.json([])),
    );
    return count;
  }

  it("does not ask again while nothing on the page downloads", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const count = counting(() => [makeMovieCard({ state: "have", requestable: false })]);
    renderBrowse();
    await screen.findByText("In library");

    await act(() => vi.advanceTimersByTimeAsync(30_000));
    expect(count.movies).toBe(1);
  });

  it("follows a download's progress while one downloads", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const count = counting(() => [
      makeMovieCard({ state: "downloading", download_progress: 0.5, requestable: false }),
    ]);
    renderBrowse();
    await screen.findByText("Downloading 50%");

    await act(() => vi.advanceTimersByTimeAsync(11_000));
    expect(count.movies).toBeGreaterThanOrEqual(3);
  });
});

describe("Browse palette A contrast", () => {
  it("keeps a card's title, state and kind at AA on the page", async () => {
    trending();
    renderBrowse();

    const status = await screen.findByText("You requested");
    expectText("card status", classesOf(status), surfaceOf(status));
    const kind = within(screen.getByRole("list")).getAllByText("Series · 2025")[0];
    expectText("card kind", classesOf(kind), surfaceOf(kind));
  });
});
