import { afterEach, describe, expect, it, vi } from "vitest";
import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Route, Routes } from "react-router";
import { http, HttpResponse } from "msw";
import { Toaster } from "sonner";

import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { apiError, makeEpisodesReady, makeRequestView } from "@/test/fixtures";
import { makePortalRequests } from "@/test/mockups/portal";
import type { RequestView } from "@/lib/requestApi";
import { MyRequests } from "@/routes/request/MyRequests";
import { classesOf, expectText, surfaceOf } from "@/test/contrast";

function serve(requests: RequestView[] | (() => Response)) {
  const count = { calls: 0 };
  server.use(
    http.get("/api/request/me/requests", () => {
      count.calls += 1;
      return typeof requests === "function" ? requests() : HttpResponse.json(requests);
    }),
  );
  return count;
}

function renderPage() {
  return renderWithProviders(
    <>
      <Routes>
        <Route path="/request/me" element={<MyRequests />} />
        <Route path="/request/browse" element={<div>Browse page</div>} />
      </Routes>
      <Toaster />
    </>,
    ["/request/me"],
  );
}

const GONE_STARGATE = makeRequestView({
  id: 2,
  title: "Stargate",
  year: 1994,
  tmdb_id: 2164,
  poster_url: null,
  status: "completed",
  progress: { kind: "gone" },
  action: "ask_again",
});

const rowsOf = (group: string) =>
  within(screen.getByRole("region", { name: group }))
    .getAllByRole("listitem")
    .map((row) => row.textContent);

afterEach(() => {
  vi.useRealTimers();
});

describe("MyRequests", () => {
  it("lists what is on the way with its status line, then what is in the library", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    vi.setSystemTime(new Date("2026-11-15T12:00:00Z"));
    serve(makePortalRequests());
    renderPage();

    await screen.findByText("Downloading, 62%");
    expect(rowsOf("On the way")).toEqual([
      "WildwoodMovie · 2026Downloading, 62%Cancel",
      "Wild Horse NineMovie · 2026Waiting for digital release on 3 DecCancel",
      "Street FighterMovie · 2026Waiting for release, no date yetCancel",
    ]);
    expect(rowsOf("In library")).toEqual([
      "Ali G: Who Iz I?Movie · 2026In library since 2 Nov",
      "Avatar: The Last AirbenderSeries · 202416 episodes ready",
    ]);
  });

  it("stands each request where what it brought is, each group the newest first", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    vi.setSystemTime(new Date("2026-12-22T12:00:00Z"));
    const series = { kind: "series", tmdb_id: null, poster_url: null } as const;
    serve([
      makeRequestView({
        ...series,
        id: 6,
        tvdb_id: 361,
        title: "The Promised Land",
        status: "approved",
        progress: {
          kind: "episodes",
          ...makeEpisodesReady(8, 9, "2026-12-25T00:00:00Z"),
          download_progress: null,
        },
        action: null,
      }),
      makeRequestView({
        ...series,
        id: 5,
        tvdb_id: 362,
        title: "Harry Potter",
        status: "approved",
        progress: { kind: "waiting_to_air", on: "2026-12-25T00:00:00Z" },
      }),
      makeRequestView({
        ...series,
        id: 1,
        tvdb_id: 363,
        title: "12 12 12",
        status: "completed",
        progress: {
          kind: "episodes",
          ...makeEpisodesReady(1, 7, "2026-12-24T00:00:00Z"),
          download_progress: null,
        },
      }),
      GONE_STARGATE,
    ]);
    renderPage();

    await screen.findByText("8 of 9 episodes ready");
    expect(rowsOf("On the way")).toEqual([
      "The Promised LandSeries · 20248 of 9 episodes readyNext one Fri 25 Dec",
      "Harry PotterSeries · 2024Starts Fri 25 DecCancel",
    ]);
    expect(rowsOf("In library")).toEqual([
      "12 12 12Series · 20241 of 7 episodes readyNext one Thu 24 Dec",
    ]);
    expect(rowsOf("Earlier")).toEqual(["StargateMovie · 1994No longer in the libraryAsk again"]);
  });

  it("says that nothing is on the way only while no part below says what is", async () => {
    serve([GONE_STARGATE]);
    const { unmount } = renderPage();
    expect(screen.queryByText("Nothing on the way")).toBeNull();
    expect(await screen.findByText("Nothing on the way")).toBeInTheDocument();
    unmount();

    serve([GONE_STARGATE, ...makePortalRequests()]);
    renderPage();
    const first = await screen.findByRole("region", { name: "On the way" });
    const title = screen.getByRole("heading", { level: 1, name: "My requests" });
    expect(screen.queryByText(/nothing on the way|\d on the way/i)).toBeNull();
    expect(title.compareDocumentPosition(first)).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
  });

  it("opens each request's title from its row", async () => {
    serve([
      makeRequestView({ id: 2, title: "Stargate", tmdb_id: 2164 }),
      makeRequestView({ id: 3, kind: "series", title: "Andor", tmdb_id: null, tvdb_id: 393189 }),
    ]);
    renderPage();

    expect(await screen.findByRole("link", { name: "Stargate" })).toHaveAttribute(
      "href",
      "/request/browse/movies/2164",
    );
    expect(screen.getByRole("link", { name: "Andor" })).toHaveAttribute(
      "href",
      "/request/browse/series/393189",
    );
  });

  it("says a gone title muted, with no dot", async () => {
    serve([GONE_STARGATE]);
    renderPage();

    const line = await screen.findByText("No longer in the library");
    expect(line).toHaveClass("text-muted-foreground");
    expect(line.childElementCount).toBe(0);
  });

  it("asks again for the same seasons and takes the request back with Undo", async () => {
    const user = userEvent.setup();
    const gone = makeRequestView({
      id: 4,
      kind: "series",
      title: "Severance",
      tmdb_id: null,
      tvdb_id: 371980,
      season_partial: [1, 2],
      status: "completed",
      progress: { kind: "gone" },
      action: "ask_again",
    });
    const again = { ...gone, id: 9, status: "pending", progress: null, action: "cancel" } as const;
    let listed: RequestView[] = [gone];
    const posted: unknown[] = [];
    serve(() => HttpResponse.json(listed));
    server.use(
      http.post("/api/request/series", async ({ request }) => {
        posted.push(await request.json());
        listed = [again];
        return HttpResponse.json(again, { status: 201 });
      }),
      http.delete("/api/request/me/requests/9", () => {
        listed = [gone];
        return new HttpResponse(null, { status: 204 });
      }),
    );
    renderPage();

    await user.click(await screen.findByRole("button", { name: "Ask again" }));

    expect(await screen.findByText("Requested “Severance”")).toBeInTheDocument();
    expect(posted).toEqual([{ tvdb_id: 371980, season_partial: [1, 2] }]);
    expect(await screen.findByRole("region", { name: "On the way" })).toBeInTheDocument();
    expect(screen.queryByRole("region", { name: "Earlier" })).not.toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Undo" }));
    expect(await screen.findByText("Cancelled “Severance”")).toBeInTheDocument();
    expect(await screen.findByRole("region", { name: "Earlier" })).toBeInTheDocument();
  });

  it("offers no Undo for a request whose movie was there already", async () => {
    const user = userEvent.setup();
    serve([GONE_STARGATE]);
    server.use(
      http.post("/api/request/movies", () =>
        HttpResponse.json(
          { ...GONE_STARGATE, id: 9, status: "completed", progress: null, action: null },
          { status: 201 },
        ),
      ),
    );
    renderPage();

    await user.click(await screen.findByRole("button", { name: "Ask again" }));

    expect(await screen.findByText("Requested “Stargate”")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Undo" })).not.toBeInTheDocument();
  });

  it("re-reads the list without a word when the title is not open to a request any more", async () => {
    const user = userEvent.setup();
    let taken = false;
    serve(() => HttpResponse.json([{ ...GONE_STARGATE, action: taken ? null : "ask_again" }]));
    server.use(
      http.post("/api/request/movies", () => {
        taken = true;
        return apiError(409, "conflict", "Already requested.");
      }),
    );
    renderPage();

    await user.click(await screen.findByRole("button", { name: "Ask again" }));

    await waitFor(() =>
      expect(screen.queryByRole("button", { name: "Ask again" })).not.toBeInTheDocument(),
    );
    expect(screen.getByText("No longer in the library")).toBeInTheDocument();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("shows any other failure to ask again under the row", async () => {
    const user = userEvent.setup();
    serve([GONE_STARGATE]);
    server.use(
      http.post("/api/request/movies", () => apiError(502, "upstream", "TMDB timed out.")),
    );
    renderPage();

    await user.click(await screen.findByRole("button", { name: "Ask again" }));

    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("TMDB timed out.");
    expect(alert.closest("li")).toHaveTextContent("Stargate");
  });

  it("draws the download's bar under its status line", async () => {
    serve(makePortalRequests());
    renderPage();

    const bar = await screen.findByRole("progressbar", { name: "Download progress" });
    expect(bar).toHaveAttribute("aria-valuenow", "62");
  });

  it("names a partial series request's seasons", async () => {
    serve([
      makeRequestView({
        id: 1,
        kind: "series",
        title: "Severance",
        year: 2022,
        status: "approved",
        season_partial: [1, 2],
        progress: null,
      }),
    ]);
    renderPage();

    expect(await screen.findByText("Series · 2022 · Seasons 1 and 2")).toBeInTheDocument();
  });

  it("names a requested Specials season as the title page does", async () => {
    serve([
      makeRequestView({
        id: 1,
        kind: "series",
        title: "Severance",
        year: 2022,
        status: "pending",
        season_partial: [0, 1],
        progress: null,
      }),
    ]);
    renderPage();

    const meta = await screen.findByText(/^Series · 2022 · /);
    expect(meta.textContent).toContain("Specials");
    expect(meta.textContent).not.toMatch(/Seasons? 0\b/);
  });

  it("cancels a request that downloads and says so once its row is gone", async () => {
    const user = userEvent.setup();
    let listed = [
      makeRequestView({
        id: 7,
        title: "Dune: Part Two",
        status: "approved",
        progress: { kind: "downloading", progress: 0.62 },
        action: "cancel",
      }),
    ];
    serve(() => HttpResponse.json(listed));
    server.use(
      http.delete("/api/request/me/requests/7", () => {
        listed = [];
        return new HttpResponse(null, { status: 204 });
      }),
    );
    renderPage();

    expect(await screen.findByText("Downloading, 62%")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Cancel" }));

    expect(await screen.findByText("Cancelled “Dune: Part Two”")).toBeInTheDocument();
    expect(screen.getByText(/^Nothing requested yet/)).toBeInTheDocument();
  });

  it("shows a refused cancel under its row, read again, with no toast", async () => {
    const user = userEvent.setup();
    const sentence = "Part of this has already arrived, so it can't be cancelled.";
    let arrived = false;
    serve(() =>
      HttpResponse.json([
        makeRequestView({
          id: 7,
          kind: "series",
          status: "approved",
          progress: {
            kind: "episodes",
            ...makeEpisodesReady(arrived ? 1 : 0, 9),
            download_progress: null,
          },
          action: arrived ? null : "cancel",
        }),
      ]),
    );
    server.use(
      http.delete("/api/request/me/requests/7", () => {
        arrived = true;
        return apiError(409, "conflict", sentence);
      }),
    );
    renderPage();

    await user.click(await screen.findByRole("button", { name: "Cancel" }));

    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent(sentence);
    expect(alert.closest("li")).toHaveTextContent("1 of 9 episodes ready");
    expect(screen.queryByRole("button", { name: "Cancel" })).not.toBeInTheDocument();
    expect(document.querySelector("[data-sonner-toast]")).toBeNull();
  });

  it("lists a declined request with its reason, and no Cancel", async () => {
    serve([
      makeRequestView({
        id: 3,
        title: "Dune: Part Two",
        status: "declined",
        decline_reason: "Already on the shelf",
      }),
    ]);
    renderPage();

    expect(await screen.findByRole("region", { name: "Declined" })).toBeInTheDocument();
    expect(rowsOf("Declined")).toEqual(["Dune: Part TwoMovie · 2024DeclinedAlready on the shelf"]);
    expect(screen.queryByRole("button", { name: "Cancel" })).not.toBeInTheDocument();
  });

  it("loads posters through the artwork proxy", async () => {
    serve([makeRequestView({ poster_url: "https://image.tmdb.org/t/p/original/dune.jpg" })]);
    const { container } = renderPage();

    await screen.findByText("Dune: Part Two");
    expect(container.querySelector("img")?.getAttribute("src")).toBe(
      `/api/artwork?url=${encodeURIComponent("https://image.tmdb.org/t/p/w342/dune.jpg")}`,
    );
  });

  it("points an empty list at Browse", async () => {
    serve([]);
    renderPage();

    expect(await screen.findByText(/Nothing requested yet/)).toBeInTheDocument();
    expect(screen.getByRole("link", { name: "Browse titles" })).toHaveAttribute(
      "href",
      "/request/browse",
    );
  });

  it("offers Retry when the list does not load", async () => {
    const user = userEvent.setup();
    let fail = true;
    serve(() =>
      fail ? apiError(500, "internal", "boom") : HttpResponse.json(makePortalRequests()),
    );
    renderPage();

    const alert = await screen.findByRole("alert");
    expect(screen.queryByText("Nothing on the way")).toBeNull();
    fail = false;
    await user.click(within(alert).getByRole("button", { name: "Retry" }));
    expect(await screen.findByRole("region", { name: "On the way" })).toBeInTheDocument();
  });

  it.each(["pending", "approved"] as const)(
    "asks again within 5 s while a request is %s",
    async (status) => {
      vi.useFakeTimers({ shouldAdvanceTime: true });
      const open = serve([makeRequestView({ status, title: "Wildwood", progress: null })]);
      renderPage();
      await screen.findByRole("region", { name: "On the way" });

      await act(() => vi.advanceTimersByTimeAsync(5_000));

      await waitFor(() => expect(open.calls).toBe(2));
    },
  );

  it("moves the bar of a download under a finished request", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    let progress = 0.4;
    serve(() =>
      HttpResponse.json([
        makeRequestView({
          kind: "series",
          tvdb_id: 361,
          tmdb_id: null,
          status: "completed",
          progress: {
            kind: "episodes",
            ...makeEpisodesReady(8, 9),
            download_progress: progress,
          },
        }),
      ]),
    );
    renderPage();
    expect(await screen.findByText("Downloading, 40%")).toBeInTheDocument();
    progress = 0.9;

    await act(() => vi.advanceTimersByTimeAsync(5_000));

    expect(await screen.findByText("Downloading, 90%")).toBeInTheDocument();
  });

  it("asks once in 30 s when every request is completed or declined", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const closed = serve([
      ...makePortalRequests().filter((request) => request.status === "completed"),
      makeRequestView({ id: 40, status: "declined", title: "Sinners", decline_reason: "Seen it" }),
    ]);
    renderPage();
    await screen.findByRole("region", { name: "In library" });

    await act(() => vi.advanceTimersByTimeAsync(30_000));

    expect(closed.calls).toBe(1);
  });
});

describe("MyRequests palette A contrast", () => {
  it("keeps each status line and the meta line at AA", async () => {
    serve(makePortalRequests());
    renderPage();

    for (const text of ["Downloading, 62%", "In library since 2 Nov", "Movie · 2026"]) {
      const node = (await screen.findAllByText(text))[0];
      expectText(text, classesOf(node), surfaceOf(node));
    }
  });
});
