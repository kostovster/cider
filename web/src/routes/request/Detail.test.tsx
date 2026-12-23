import { afterEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Route, Routes } from "react-router";
import { http, HttpResponse } from "msw";
import { Toaster } from "sonner";

import { PLEX_LISTING, servePlexLink } from "@/test/plex";
import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import {
  apiError,
  makeEpisodesReady,
  makeMovieBrowseDetail,
  makeRequestView,
  makeRookieDetail,
  makeSeriesBrowseDetail,
} from "@/test/fixtures";
import { MovieDetail, SeriesDetail } from "@/routes/request/Detail";
import type { MovieBrowseDetailView, SeriesBrowseDetailView } from "@/lib/requestApi";
import { classesOf, expectText, surfaceOf } from "@/test/contrast";

function renderAt(path: string) {
  return renderWithProviders(
    <>
      <Routes>
        <Route path="/request/browse/movies/:tmdbId" element={<MovieDetail />} />
        <Route path="/request/browse/series/:tvdbId" element={<SeriesDetail />} />
      </Routes>
      <Toaster />
    </>,
    [path],
  );
}

afterEach(() => {
  vi.useRealTimers();
});

type Season = SeriesBrowseDetailView["season_states"][number];

function season(number: number, overrides: Partial<Season> = {}): Season {
  const { episodes = null, requested = false, wanted = false } = overrides;
  const whole = episodes !== null && episodes.aired > 0 && episodes.ready === episodes.aired;
  const taken = whole || requested || wanted;
  return {
    number,
    episode_count: 10,
    episodes: null,
    requested: false,
    wanted: false,
    requestable: !taken,
    ...overrides,
  };
}

function serveSeries(detail: SeriesBrowseDetailView) {
  const posted: unknown[] = [];
  server.use(
    http.get(`/api/request/browse/series/${detail.tvdb_id}`, () => HttpResponse.json(detail)),
    http.post("/api/request/series", async ({ request }) => {
      posted.push(await request.json());
      return HttpResponse.json(
        { id: 1, kind: "series", status: "pending", title: detail.title, season_partial: [] },
        { status: 201 },
      );
    }),
  );
  return posted;
}

const seasonRows = () =>
  within(screen.getByRole("region", { name: "Seasons" }))
    .getAllByRole("listitem")
    .map((row) => row.textContent);

describe("MovieDetail", () => {
  // The movie's page, whose state follows what is asked and taken back.
  function serveMovie() {
    const requested = { state: "requested", requested_by_me: true, requestable: false } as const;
    const seen = { mine: false, posted: [] as unknown[] };
    server.use(
      http.get("/api/request/browse/movies/693134", () =>
        HttpResponse.json(makeMovieBrowseDetail(seen.mine ? requested : {})),
      ),
      http.post("/api/request/movies", async ({ request }) => {
        seen.posted.push(await request.json());
        seen.mine = true;
        return HttpResponse.json(
          makeRequestView({ id: 9, title: "Dune: Part Two", status: "approved", action: "cancel" }),
          { status: 201 },
        );
      }),
    );
    return seen;
  }

  it("stays on the title and shows it as requested", async () => {
    const user = userEvent.setup();
    const seen = serveMovie();
    renderAt("/request/browse/movies/693134");

    expect(await screen.findByRole("heading", { name: "Dune: Part Two" })).toBeInTheDocument();
    expect(screen.getByText(/^Movie · 2024/)).toHaveTextContent(
      "Movie · 2024 · 2 h 46 min · Science Fiction",
    );
    await user.click(screen.getByRole("button", { name: "Request movie" }));

    expect(await screen.findByText("Requested “Dune: Part Two”")).toBeInTheDocument();
    expect(screen.getByText("You requested")).toBeInTheDocument();
    expect(screen.getByRole("heading", { name: "Dune: Part Two" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /Request/ })).not.toBeInTheDocument();
    expect(seen.posted).toEqual([{ tmdb_id: 693134 }]);
  });

  it("takes the request back from the notice", async () => {
    const user = userEvent.setup();
    const seen = serveMovie();
    server.use(
      http.delete("/api/request/me/requests/9", () => {
        seen.mine = false;
        return new HttpResponse(null, { status: 204 });
      }),
    );
    renderAt("/request/browse/movies/693134");

    await user.click(await screen.findByRole("button", { name: "Request movie" }));
    await user.click(await screen.findByRole("button", { name: "Undo" }));

    expect(await screen.findByText("Cancelled “Dune: Part Two”")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Request movie" })).toBeEnabled();
  });

  it("says why a request that something arrived for is not taken back", async () => {
    const user = userEvent.setup();
    const sentence = "Part of this has already arrived, so it can't be cancelled.";
    serveMovie();
    server.use(
      http.delete("/api/request/me/requests/9", () => apiError(409, "conflict", sentence)),
    );
    renderAt("/request/browse/movies/693134");

    await user.click(await screen.findByRole("button", { name: "Request movie" }));
    await user.click(await screen.findByRole("button", { name: "Undo" }));

    expect(await screen.findByText(sentence)).toBeInTheDocument();
    expect(screen.getByText("You requested")).toBeInTheDocument();
  });

  it("shows the state after a 409, with no error", async () => {
    const user = userEvent.setup();
    let taken = false;
    server.use(
      http.get("/api/request/browse/movies/693134", () =>
        HttpResponse.json(
          makeMovieBrowseDetail(taken ? { state: "requested", requestable: false } : {}),
        ),
      ),
      http.post("/api/request/movies", () => {
        taken = true;
        return apiError(409, "conflict", "Someone already requested this.");
      }),
    );
    renderAt("/request/browse/movies/693134");

    await user.click(await screen.findByRole("button", { name: "Request movie" }));

    expect(await screen.findByText("Requested")).toBeInTheDocument();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(document.querySelector("[data-sonner-toast]")).toBeNull();
  });

  it("shows any other failure under the button, with no toast", async () => {
    const user = userEvent.setup();
    server.use(
      http.get("/api/request/browse/movies/693134", () =>
        HttpResponse.json(makeMovieBrowseDetail()),
      ),
      http.post("/api/request/movies", () => apiError(502, "upstream", "TMDB timed out.")),
    );
    renderAt("/request/browse/movies/693134");

    await user.click(await screen.findByRole("button", { name: "Request movie" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("TMDB timed out.");
    expect(screen.getByRole("button", { name: "Request movie" })).toBeEnabled();
    expect(document.querySelector("[data-sonner-toast]")).toBeNull();
  });

  it("follows a requested movie into its download", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    let found = false;
    server.use(
      http.get("/api/request/browse/movies/693134", () =>
        HttpResponse.json(
          makeMovieBrowseDetail({
            requestable: false,
            ...(found
              ? { state: "downloading", download_progress: 0.05 }
              : { state: "requested", requested_by_me: true }),
          }),
        ),
      ),
    );
    renderAt("/request/browse/movies/693134");

    expect(await screen.findByText("You requested")).toBeInTheDocument();
    found = true;
    await act(() => vi.advanceTimersByTimeAsync(5_500));
    expect(await screen.findByText("Downloading 5%")).toBeInTheDocument();
  });

  it.each([
    {
      name: "one out in cinemas alone",
      movie: {
        only_in_cinemas_since: "2026-12-18T00:00:00Z",
        next_release: { release: "digital", on: "2027-01-19T00:00:00Z" },
      },
      says: "In cinemas since 18 DecDigital release on 19 Jan",
      button: true,
    },
    {
      name: "one requested while out in cinemas alone",
      movie: {
        state: "requested",
        requested_by_me: true,
        requestable: false,
        only_in_cinemas_since: "2026-12-18T00:00:00Z",
        next_release: { release: "digital", on: "2027-01-19T00:00:00Z" },
      },
      says: "You requestedIn cinemas since 18 Dec · Digital release on 19 Jan",
      button: false,
    },
    {
      name: "one the library waits for",
      movie: {
        state: "in_library",
        requestable: false,
        next_release: { release: "cinema", on: "2027-06-30T00:00:00Z" },
      },
      says: "ComingCinema release on 30 Jun 2027",
      button: false,
    },
    {
      name: "one with no known date",
      movie: { next_release: { release: null, on: null } },
      says: "No release date yet",
      button: true,
    },
  ] satisfies {
    name: string;
    movie: Partial<MovieBrowseDetailView>;
    says: string;
    button: boolean;
  }[])("says where a movie stands and what comes next: $name", async ({ movie, says, button }) => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    vi.setSystemTime(new Date("2026-12-22T12:00:00Z"));
    server.use(
      http.get("/api/request/browse/movies/693134", () =>
        HttpResponse.json(makeMovieBrowseDetail(movie)),
      ),
    );
    renderAt("/request/browse/movies/693134");

    const line = await screen.findByText(/release date yet|release on/);
    expect(line.parentElement?.textContent).toBe(says);
    expect(screen.queryByRole("button", { name: "Request movie" }) !== null).toBe(button);
  });

  it("shows the state of a movie that cannot be requested, in place of the button", async () => {
    server.use(
      http.get("/api/request/browse/movies/693134", () =>
        HttpResponse.json(
          makeMovieBrowseDetail({ state: "requested", requested_by_me: true, requestable: false }),
        ),
      ),
    );
    renderAt("/request/browse/movies/693134");

    expect(await screen.findByText("You requested")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /Request/ })).not.toBeInTheDocument();
  });

  it("follows a download with its percent and bar", async () => {
    server.use(
      http.get("/api/request/browse/movies/693134", () =>
        HttpResponse.json(
          makeMovieBrowseDetail({
            state: "downloading",
            download_progress: 0.62,
            requestable: false,
          }),
        ),
      ),
    );
    renderAt("/request/browse/movies/693134");

    expect(await screen.findByText("Downloading 62%")).toBeInTheDocument();
    expect(screen.getByRole("progressbar", { name: "Download progress" })).toHaveAttribute(
      "aria-valuenow",
      "62",
    );
  });

  it("offers Retry when the title does not load", async () => {
    server.use(
      http.get("/api/request/browse/movies/693134", () => apiError(502, "upstream", "down")),
    );
    renderAt("/request/browse/movies/693134");

    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("Could not load this title");
    expect(within(alert).getByRole("button", { name: "Retry" })).toBeInTheDocument();
  });

  it("says requests are not set up while the owner has no TMDB key", async () => {
    server.use(
      http.get("/api/request/browse/movies/693134", () =>
        apiError(503, "unavailable", "movie library disabled"),
      ),
    );
    renderAt("/request/browse/movies/693134");

    expect(await screen.findByText("Requests aren't set up yet")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Retry" })).toBeNull();
    expect(screen.queryByText("movie library disabled")).toBeNull();
  });

  it("loads the poster through the artwork proxy", async () => {
    server.use(
      http.get("/api/request/browse/movies/693134", () =>
        HttpResponse.json(
          makeMovieBrowseDetail({ poster_url: "https://image.tmdb.org/t/p/original/p.jpg" }),
        ),
      ),
    );
    const { container } = renderAt("/request/browse/movies/693134");

    await screen.findByRole("heading", { name: "Dune: Part Two" });
    expect(container.querySelector("img")?.getAttribute("src")).toBe(
      `/api/artwork?url=${encodeURIComponent("https://image.tmdb.org/t/p/w342/p.jpg")}`,
    );
  });
});

describe("SeriesDetail", () => {
  it("draws the title page: facts, the whole-series request and the season list", async () => {
    serveSeries(makeRookieDetail());
    renderAt("/request/browse/series/204");

    expect(await screen.findByRole("heading", { name: "The Rookie" })).toBeInTheDocument();
    expect(screen.getByText(/^Series · 2018/)).toHaveTextContent(
      "Series · 2018 · ABC · 8 seasons · Drama, Crime",
    );
    expect(screen.getByRole("button", { name: "Request series" })).toBeInTheDocument();
    expect(screen.getByText("Seasons 1 to 8, plus new seasons")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Choose seasons instead" })).toBeInTheDocument();
    expect(seasonRows()).toEqual([
      "Seasons135 episodes",
      "Season 120 episodes",
      "Season 220 episodes",
      "Season 314 episodes",
      "Season 422 episodes",
      "Season 522 episodes",
      "Season 610 episodes",
      "Season 718 episodes",
      "Season 89 episodes",
    ]);
  });

  it("requests the whole series with no season list", async () => {
    const user = userEvent.setup();
    const posted = serveSeries(makeRookieDetail());
    renderAt("/request/browse/series/204");

    await user.click(await screen.findByRole("button", { name: "Request series" }));

    expect(await screen.findByText("Requested “The Rookie”")).toBeInTheDocument();
    expect(posted).toEqual([{ tvdb_id: 204, season_partial: [] }]);
  });

  it("offers the seasons left once some were requested", async () => {
    const user = userEvent.setup();
    const seasons = (requested: boolean) => [
      season(1, { episodes: makeEpisodesReady(10, 10) }),
      season(2, { requested }),
      season(3),
    ];
    let asked = false;
    server.use(
      http.get("/api/request/browse/series/371980", () =>
        HttpResponse.json(
          makeSeriesBrowseDetail({
            state: "partial",
            episodes: makeEpisodesReady(10, 30),
            season_states: seasons(asked),
          }),
        ),
      ),
      http.post("/api/request/series", () => {
        asked = true;
        return HttpResponse.json(makeRequestView({ id: 9, kind: "series", title: "Severance" }), {
          status: 201,
        });
      }),
    );
    renderAt("/request/browse/series/371980");

    await user.click(await screen.findByRole("checkbox", { name: "Season 3" }));
    await user.click(screen.getByRole("button", { name: "Request season 2" }));

    expect(await screen.findByRole("button", { name: "Request season 3" })).toBeEnabled();
    expect(screen.getByRole("checkbox", { name: "Season 2" })).toBeDisabled();
    expect(screen.getByRole("checkbox", { name: "Season 3" })).toBeChecked();
  });

  it("drops a picked season someone else took meanwhile", async () => {
    const user = userEvent.setup();
    let taken = false;
    server.use(
      http.get("/api/request/browse/series/204", () =>
        HttpResponse.json(
          makeRookieDetail({
            season_states: [season(1), season(2, { requested: taken }), season(3)],
          }),
        ),
      ),
      http.post("/api/request/series", () => {
        taken = true;
        return apiError(409, "conflict", "Already requested.");
      }),
    );
    renderAt("/request/browse/series/204");

    await user.click(await screen.findByRole("button", { name: "Choose seasons instead" }));
    await user.click(screen.getByRole("checkbox", { name: "Season 3" }));
    await user.click(screen.getByRole("button", { name: "Request 2 seasons" }));

    expect(await screen.findByRole("button", { name: "Request season 1" })).toBeEnabled();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("chooses seasons instead, every regular one ticked and the specials not", async () => {
    const user = userEvent.setup();
    const posted = serveSeries(makeRookieDetail());
    renderAt("/request/browse/series/204");

    await user.click(await screen.findByRole("button", { name: "Choose seasons instead" }));
    expect(screen.getByRole("checkbox", { name: "Season 1" })).toBeChecked();
    expect(screen.getByRole("checkbox", { name: "Specials" })).not.toBeChecked();
    expect(screen.getByRole("button", { name: "Request 8 seasons" })).toBeInTheDocument();

    for (const n of [3, 4, 5, 6, 7, 8]) {
      await user.click(screen.getByRole("checkbox", { name: `Season ${n}` }));
    }
    await user.click(screen.getByRole("button", { name: "Request 2 seasons" }));

    await waitFor(() => expect(posted).toEqual([{ tvdb_id: 204, season_partial: [1, 2] }]));
  });

  it("goes back from choosing to the whole series", async () => {
    const user = userEvent.setup();
    serveSeries(makeRookieDetail());
    renderAt("/request/browse/series/204");

    await user.click(await screen.findByRole("button", { name: "Choose seasons instead" }));
    await user.click(screen.getByRole("button", { name: "Request the whole series instead" }));

    expect(screen.getByRole("button", { name: "Request series" })).toBeInTheDocument();
    expect(screen.queryByRole("checkbox")).not.toBeInTheDocument();
  });

  it("asks by season only once a season is taken, its taken seasons locked and named", async () => {
    const user = userEvent.setup();
    const posted = serveSeries(
      makeSeriesBrowseDetail({
        state: "partial",
        season_count: 4,
        episodes: makeEpisodesReady(10, 30),
        season_states: [
          season(1, { episodes: makeEpisodesReady(10, 10) }),
          season(2, { requested: true }),
          season(3, { wanted: true }),
          season(4),
        ],
      }),
    );
    renderAt("/request/browse/series/371980");

    expect(await screen.findByRole("button", { name: "Request season 4" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Request series" })).not.toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: "Request the whole series instead" }),
    ).not.toBeInTheDocument();
    for (const [n, note] of [
      [1, "10 episodes ready"],
      [2, "Requested"],
      [3, "Coming"],
    ] as const) {
      const box = screen.getByRole("checkbox", { name: `Season ${n}` });
      expect(box).toBeDisabled();
      expect(box.closest("label")).toHaveTextContent(note);
    }
    expect(screen.getByText("Coming")).toHaveClass("text-status-upcoming");

    await user.click(screen.getByRole("button", { name: "Request season 4" }));
    await waitFor(() => expect(posted).toEqual([{ tvdb_id: 371980, season_partial: [4] }]));
  });

  it("locks a season served as not requestable and withholds the whole series", async () => {
    serveSeries(
      makeRookieDetail({
        season_count: 3,
        season_states: [season(1), season(2, { requestable: false }), season(3)],
      }),
    );
    renderAt("/request/browse/series/204");

    expect(await screen.findByRole("button", { name: "Request 2 seasons" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Request series" })).not.toBeInTheDocument();
    expect(screen.getByRole("checkbox", { name: "Season 2" })).toBeDisabled();
  });

  it("offers no whole series the server would refuse, though every listed season is free", async () => {
    serveSeries(makeRookieDetail({ whole_series_requestable: false }));
    renderAt("/request/browse/series/204");

    expect(await screen.findByRole("button", { name: "Request 8 seasons" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Request series" })).not.toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: "Request the whole series instead" }),
    ).not.toBeInTheDocument();
  });

  it("shows the series state in place of a choice when no season is open", async () => {
    serveSeries(
      makeSeriesBrowseDetail({
        state: "partial",
        requestable: true,
        episodes: makeEpisodesReady(10, 11, "2026-12-25T00:00:00Z"),
        season_states: [
          season(1, { episodes: makeEpisodesReady(10, 10) }),
          season(2, { wanted: true }),
        ],
      }),
    );
    renderAt("/request/browse/series/371980");

    expect(await screen.findByText("10 of 11 episodes ready")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /Request/ })).not.toBeInTheDocument();
    expect(screen.queryByRole("checkbox")).not.toBeInTheDocument();
  });

  it("says what can be watched of a series held in part above what can still be asked for", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    vi.setSystemTime(new Date("2026-12-22T12:00:00Z"));
    serveSeries(
      makeSeriesBrowseDetail({
        state: "partial",
        episodes: makeEpisodesReady(8, 9, "2026-12-25T00:00:00Z"),
        download_progress: 0.62,
        season_states: [
          season(1, { episodes: makeEpisodesReady(5, 6) }),
          season(2, { episodes: makeEpisodesReady(3, 3, "2026-12-25T00:00:00Z") }),
          season(3, { episodes: makeEpisodesReady(0, 0, "2027-02-05T00:00:00Z"), wanted: true }),
          season(4, { episodes: makeEpisodesReady(0, 0, "2027-03-05T00:00:00Z") }),
        ],
      }),
    );
    renderAt("/request/browse/series/371980");

    const ready = await screen.findByText("8 of 9 episodes ready");
    expect(ready.parentElement).toHaveTextContent(
      /^8 of 9 episodes readyNext one Fri 25 DecDownloading 62%$/,
    );
    expect(ready).toHaveClass("text-status-available");
    expect(screen.getByRole("progressbar", { name: "Download progress" })).toHaveAttribute(
      "aria-valuenow",
      "62",
    );
    expect(screen.getByRole("button", { name: "Request 2 seasons" })).toBeInTheDocument();
    const rows = within(screen.getByRole("region", { name: "Seasons" }))
      .getAllByRole("listitem")
      .slice(1);
    expect(rows.map((row) => row.textContent)).toEqual([
      "Season 15 of 6 episodes ready10 episodes",
      "Season 23 episodes readyNext one Fri 25 Dec10 episodes",
      "Season 3ComingStarts Fri 5 Feb10 episodes",
      "Season 410 episodes",
    ]);
    expect(screen.getByRole("checkbox", { name: "Season 1" })).toBeEnabled();
    expect(screen.getByRole("checkbox", { name: "Season 2" })).toBeDisabled();
  });

  it("says when a requested series starts", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    vi.setSystemTime(new Date("2026-12-22T12:00:00Z"));
    serveSeries(
      makeRookieDetail({
        state: "requested",
        requested_by_me: true,
        requestable: false,
        episodes: makeEpisodesReady(0, 0, "2026-12-25T00:00:00Z"),
      }),
    );
    renderAt("/request/browse/series/204");

    const state = await screen.findByText("You requested");
    expect(state.parentElement).toHaveTextContent(/^You requestedStarts Fri 25 Dec$/);
  });

  it("asks for a season to be ticked once every season is unticked", async () => {
    const user = userEvent.setup();
    serveSeries(makeRookieDetail({ season_states: [season(0), season(1), season(2)] }));
    renderAt("/request/browse/series/204");

    await user.click(await screen.findByRole("button", { name: "Choose seasons instead" }));
    await user.click(screen.getByRole("checkbox", { name: "Season 1" }));
    await user.click(screen.getByRole("checkbox", { name: "Season 2" }));

    expect(screen.getByRole("button", { name: "Choose a season" })).toBeDisabled();
    await user.click(screen.getByRole("checkbox", { name: "Specials" }));
    expect(screen.getByRole("button", { name: "Request the specials" })).toBeEnabled();
  });

  it("shows the state of a series that cannot be requested, with no choice", async () => {
    serveSeries(
      makeRookieDetail({
        state: "have",
        requestable: false,
        episodes: makeEpisodesReady(135, 135),
      }),
    );
    renderAt("/request/browse/series/204");

    expect(await screen.findByText("135 episodes ready")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /Request/ })).not.toBeInTheDocument();
    expect(screen.queryByRole("checkbox")).not.toBeInTheDocument();
  });

  it("shows a failed request under its button", async () => {
    const user = userEvent.setup();
    server.use(
      http.get("/api/request/browse/series/204", () => HttpResponse.json(makeRookieDetail())),
      http.post("/api/request/series", () => apiError(502, "upstream", "TMDB timed out.")),
    );
    renderAt("/request/browse/series/204");

    await user.click(await screen.findByRole("button", { name: "Request series" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("TMDB timed out.");
  });

  it("words a one-season series and one with no season yet", async () => {
    serveSeries(makeRookieDetail({ tvdb_id: 1, season_states: [season(1)], season_count: 1 }));
    const view = renderAt("/request/browse/series/1");
    expect(await screen.findByText("Season 1, plus new seasons")).toBeInTheDocument();
    view.unmount();

    serveSeries(makeRookieDetail({ tvdb_id: 2, season_states: [], season_count: 0 }));
    renderAt("/request/browse/series/2");
    expect(await screen.findByText("Every season as it airs")).toBeInTheDocument();
  });
});

describe("SeriesDetail with no season left open", () => {
  const expectStateOnly = (word: string) => {
    const seasons = screen.getByRole("region", { name: "Seasons" });
    const state = screen.getAllByText(word).filter((el) => !seasons.contains(el));
    expect(state).toHaveLength(1);
    expect(screen.queryByRole("button", { name: /Request|Choose/ })).not.toBeInTheDocument();
    expect(screen.queryByRole("checkbox")).not.toBeInTheDocument();
  };

  it("shows a state or an action for a library series every season of which wants an episode", async () => {
    // A monitored library series with no file, no download and no request is served this way.
    const detail = makeSeriesBrowseDetail({
      state: "missing",
      monitored: true,
      requestable: true,
      season_states: [season(1, { wanted: true }), season(2, { wanted: true })],
    });
    serveSeries(detail);
    renderAt(`/request/browse/series/${detail.tvdb_id}`);

    await screen.findByRole("heading", { name: "Severance" });
    const seasons = screen.getByRole("region", { name: "Seasons" });
    const outsideSeasons = [...document.querySelectorAll('[data-visual-part="status"]')].filter(
      (el) => !seasons.contains(el),
    );
    const seasonButtons = within(seasons).queryAllByRole("button");
    const actions = screen.queryAllByRole("button").filter((b) => !seasonButtons.includes(b));
    expect(outsideSeasons.length + actions.length).toBeGreaterThan(0);
  });

  it("reads Coming for a series served missing whose every season wants an episode", async () => {
    serveSeries(
      makeRookieDetail({
        state: "missing",
        monitored: true,
        requestable: true,
        season_states: [0, 1, 2].map((n) => season(n, { wanted: true })),
      }),
    );
    renderAt("/request/browse/series/204");

    await screen.findByRole("heading", { name: "The Rookie" });
    expectStateOnly("Coming");
  });

  it("reads Coming for a series served missing with its specials filed, the rest wanted", async () => {
    serveSeries(
      makeRookieDetail({
        state: "missing",
        monitored: true,
        requestable: true,
        season_states: [
          season(0, { episodes: makeEpisodesReady(4, 4) }),
          season(1, { wanted: true }),
          season(2, { wanted: true }),
        ],
      }),
    );
    renderAt("/request/browse/series/204");

    await screen.findByRole("heading", { name: "The Rookie" });
    expectStateOnly("Coming");
  });

  it.each([
    ["Requested", { state: "requested", requested_by_me: false }],
    ["You requested", { state: "requested", requested_by_me: true }],
  ] as const)("reads %s for a requested series", async (word, served) => {
    serveSeries(
      makeRookieDetail({
        ...served,
        requestable: false,
        season_states: [season(1, { requested: true }), season(2, { requested: true })],
      }),
    );
    renderAt("/request/browse/series/204");

    await screen.findByRole("heading", { name: "The Rookie" });
    expectStateOnly(word);
  });

  it("follows a downloading series with its percent and bar", async () => {
    serveSeries(
      makeRookieDetail({
        state: "downloading",
        download_progress: 0.4,
        requestable: false,
        season_states: [season(1, { wanted: true }), season(2, { requested: true })],
      }),
    );
    renderAt("/request/browse/series/204");

    await screen.findByRole("heading", { name: "The Rookie" });
    expectStateOnly("Downloading 40%");
    expect(screen.getByRole("progressbar", { name: "Download progress" })).toHaveAttribute(
      "aria-valuenow",
      "40",
    );
  });
});

describe("Portal detail palette A contrast", () => {
  it("keeps the facts, the whole-series line and each season note at AA", async () => {
    serveSeries(
      makeRookieDetail({
        season_states: [
          season(1),
          season(2, { episodes: makeEpisodesReady(10, 10) }),
          season(3, { wanted: true }),
        ],
        state: "partial",
        episodes: makeEpisodesReady(10, 20),
      }),
    );
    renderAt("/request/browse/series/204");

    const facts = await screen.findByText(/^Series · 2018/);
    expectText("facts", classesOf(facts), surfaceOf(facts));
    for (const word of ["10 episodes ready", "Coming"]) {
      const note = screen.getByText(word);
      expectText(`${word} season note`, classesOf(note), surfaceOf(note));
    }
  });
});

describe("Watch in Plex", () => {
  const MOVIE = "/api/request/browse/movies/693134";
  const HELD = { state: "have", requestable: false } as const;
  const watch = () => screen.queryByRole("link", { name: "Watch in Plex" });

  function serveTitle(detail: MovieBrowseDetailView) {
    server.use(http.get(MOVIE, () => HttpResponse.json(detail)));
  }

  function servePartSeries(overrides: Partial<SeriesBrowseDetailView> = {}) {
    serveSeries(
      makeSeriesBrowseDetail({
        state: "partial",
        requestable: true,
        episodes: makeEpisodesReady(10, 20),
        season_states: [season(1, { episodes: makeEpisodesReady(10, 10) }), season(2)],
        ...overrides,
      }),
    );
  }

  it("is the primary action of a title that nothing can be asked for, in a new tab", async () => {
    serveTitle(makeMovieBrowseDetail(HELD));
    servePlexLink(MOVIE, PLEX_LISTING);
    renderAt("/request/browse/movies/693134");

    const link = await screen.findByRole("link", { name: "Watch in Plex" });
    expect(link).toHaveAttribute("href", PLEX_LISTING.web_url);
    expect(link).toHaveAttribute("target", "_blank");
    expect(link).toHaveAttribute("rel", "noreferrer");
    expect(link).toHaveAttribute("data-variant", "default");
    expect(screen.queryByRole("button", { name: /Request/ })).not.toBeInTheDocument();
  });

  it("stands outlined above the request of a series held in part", async () => {
    const detail = { tvdb_id: 81189 };
    servePartSeries(detail);
    servePlexLink("/api/request/browse/series/81189", PLEX_LISTING);
    renderAt("/request/browse/series/81189");

    const link = await screen.findByRole("link", { name: "Watch in Plex" });
    const ask = screen.getByRole("button", { name: "Request season 2" });
    expect(link).toHaveAttribute("data-variant", "outline");
    expect(ask).toHaveAttribute("data-variant", "default");
    expect(link.compareDocumentPosition(ask) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });

  it("opens the app in place on an iPhone", async () => {
    vi.spyOn(navigator, "userAgent", "get").mockReturnValue(
      "Mozilla/5.0 (iPhone; CPU iPhone OS 18_7 like Mac OS X)",
    );
    serveTitle(makeMovieBrowseDetail(HELD));
    servePlexLink(MOVIE, PLEX_LISTING);
    renderAt("/request/browse/movies/693134");

    const link = await screen.findByRole("link", { name: "Watch in Plex" });
    expect(link).toHaveAttribute("href", PLEX_LISTING.app_url);
    expect(link).not.toHaveAttribute("target");
  });

  it("asks Plex nothing for a title nothing of which can be watched", async () => {
    const movie = servePlexLink(MOVIE, PLEX_LISTING);
    const series = servePlexLink("/api/request/browse/series/81189", PLEX_LISTING);
    serveTitle(makeMovieBrowseDetail({ state: "in_library", requestable: false }));
    renderAt("/request/browse/movies/693134");
    await screen.findByRole("heading", { level: 1 });
    cleanup();
    servePartSeries({
      tvdb_id: 81189,
      state: "missing",
      episodes: makeEpisodesReady(0, 20),
      season_states: [season(1), season(2)],
    });
    renderAt("/request/browse/series/81189");
    await screen.findByRole("heading", { level: 1 });

    expect([movie.asked, series.asked]).toEqual([0, 0]);
    expect(watch()).not.toBeInTheDocument();
  });

  it("comes by itself once Plex lists a film that has just arrived", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    serveTitle(makeMovieBrowseDetail(HELD));
    const plex = servePlexLink(MOVIE, { kind: "not_listed_yet" }, PLEX_LISTING);
    renderAt("/request/browse/movies/693134");

    expect(await screen.findByText("In library")).toBeInTheDocument();
    await waitFor(() => expect(plex.asked).toBe(1));
    expect(watch()).not.toBeInTheDocument();

    await act(() => vi.advanceTimersByTimeAsync(30_000));

    expect(await screen.findByRole("link", { name: "Watch in Plex" })).toBeInTheDocument();
  });

  it("is only missing when Plex fails, with nothing else on the page changed", async () => {
    serveTitle(makeMovieBrowseDetail(HELD));
    const plex = servePlexLink(MOVIE, 502);
    renderAt("/request/browse/movies/693134");

    expect(await screen.findByText("In library")).toBeInTheDocument();
    await waitFor(() => expect(plex.asked).toBe(1));
    expect(watch()).not.toBeInTheDocument();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });
});
