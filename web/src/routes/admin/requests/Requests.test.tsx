import { afterEach, describe, expect, it, vi } from "vitest";
import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse, ws } from "msw";
import { Toaster } from "sonner";

import type { AdminRequestView } from "@/lib/api";
import { App } from "@/App";
import { formatDayMonth } from "@/lib/format";
import { server } from "@/test/server";
import { renderWithProviders, testQueryClient } from "@/test/render";
import { stubDesktop } from "@/test/music";
import { Location } from "@/test/where";
import {
  apiError,
  makeAdminRequestView,
  makeEpisodesReady,
  makeHomeView,
  makeIdentity,
  makeMeResponse,
  makeSearchMissingView,
} from "@/test/fixtures";
import {
  adminRequestsHandler,
  makeRequestsMockup,
  type RequestListStatus,
  type RequestsMockup,
} from "@/test/mockups/requests";
import { Requests } from "@/routes/admin/requests/Requests";

const NOW = new Date();

afterEach(() => {
  vi.unstubAllGlobals();
});

type Lists = Record<RequestListStatus, AdminRequestView[] | (() => Response)>;

function serveRequests(overrides: Partial<Lists> = {}): RequestsMockup {
  const mockup = makeRequestsMockup(NOW);
  const lists: Lists = { ...mockup, ...overrides };
  server.use(
    adminRequestsHandler((status) => {
      const list = lists[status];
      return typeof list === "function" ? list() : HttpResponse.json(list);
    }),
    http.get("/api/users", () => HttpResponse.json(mockup.users)),
  );
  return mockup;
}

function renderRequests(entry = "/admin/requests") {
  return renderWithProviders(
    <>
      <Requests />
      <Toaster />
    </>,
    [entry],
  );
}

function section(name: string): HTMLElement {
  return screen.getByRole("region", { name });
}

function rowTexts(name: string): string[] {
  return within(section(name))
    .getAllByRole("listitem")
    .map((row) => row.textContent);
}

function rowOf(title: string): HTMLElement {
  const row = screen.getByText(title).closest("li");
  if (row === null) {
    throw new Error(`no row holds ${title}`);
  }
  return row;
}

describe("Requests (R2-16)", () => {
  it("lists the four parts in their drawn order with their counts", async () => {
    stubDesktop();
    serveRequests();
    renderRequests();

    expect(await screen.findByText("The Altruists")).toBeInTheDocument();
    await screen.findByText("Ali G: Who Iz I?");
    expect(screen.getAllByRole("heading", { level: 2 }).map((h) => h.textContent)).toEqual([
      "Waiting for approval",
      "On the way",
      "Completed",
    ]);
    expect(
      ["Waiting for approval", "On the way", "Completed"].map(
        (name) => within(section(name)).getAllByText(/^\d+$/)[0]?.textContent,
      ),
    ).toEqual(["2", "6", "21"]);
    expect(screen.getByRole("button", { name: "2 declined" })).toBeInTheDocument();
  });

  it("asks for a whole series with all seasons, plus new ones, newest first", async () => {
    stubDesktop();
    serveRequests();
    renderRequests();

    await screen.findByText("The Altruists");
    expect(rowTexts("Waiting for approval")).toEqual([
      expect.stringMatching(
        /^The AltruistsSeries · 2026 · sam · 2 h agoAll seasons, plus new ones/,
      ),
      expect.stringMatching(
        /^NeuromancerSeries · 2026 · kim · YesterdayAll seasons, plus new ones/,
      ),
    ]);
    expect(
      within(rowOf("The Altruists")).getByRole("button", { name: "Approve The Altruists" }),
    ).toBeInTheDocument();
    expect(
      within(rowOf("The Altruists")).getByRole("button", { name: "Decline The Altruists" }),
    ).toBeInTheDocument();
  });

  it("names the seasons of a partial series request", async () => {
    stubDesktop();
    serveRequests({
      pending: [
        makeAdminRequestView({ id: 9, kind: "series", title: "Andor", season_partial: [1, 2] }),
        makeAdminRequestView({ id: 10, kind: "series", title: "MobLand", season_partial: [3] }),
      ],
    });
    renderRequests();

    expect(await screen.findByText("Seasons 1 and 2")).toBeInTheDocument();
    expect(screen.getByText("Season 3")).toBeInTheDocument();
  });

  it("names season 0 of a partial series request the specials, as the requester reads it", async () => {
    stubDesktop();
    serveRequests({
      pending: [
        makeAdminRequestView({ id: 9, kind: "series", title: "Andor", season_partial: [0] }),
        makeAdminRequestView({ id: 10, kind: "series", title: "MobLand", season_partial: [0, 1] }),
      ],
    });
    renderRequests();

    expect(await screen.findByText("Specials")).toBeInTheDocument();
    expect(screen.getByText("Season 1 and Specials")).toBeInTheDocument();
  });

  it("shows a requester by the username before the @", async () => {
    stubDesktop();
    serveRequests();
    renderRequests();

    await screen.findByText("The Altruists");
    expect(screen.queryByText(/@example\.com/)).not.toBeInTheDocument();
    expect(within(rowOf("Wildwood")).getByText("Movie · 2026 · alex")).toBeInTheDocument();
  });

  it("lists approved requests by who needs the operator, each with one state word", async () => {
    stubDesktop();
    serveRequests();
    renderRequests();

    await screen.findByText("Klara and the Sun");
    const lines = within(section("On the way"))
      .getAllByRole("listitem")
      .map((row) => {
        const status = row.querySelector('[data-visual-part="status"]');
        return [row.querySelector("a, p")?.textContent, status?.textContent];
      });
    expect(lines).toEqual([
      ["Klara and the Sun", "Nothing found"],
      ["Wildwood", "Downloading"],
      ["Andor", "Partly downloaded"],
      ["Wild Horse Nine", "Waiting"],
      ["Street Fighter", "Waiting"],
      ["Untitled KPop Demon Hunters Sequel", "Not released"],
    ]);
    expect(within(rowOf("Wildwood")).getByText("Approved 16 days ago")).toBeInTheDocument();
    expect(screen.queryByText(/awaiting import/i)).not.toBeInTheDocument();
  });

  it("says In cinemas of an approved movie out there alone, with no Search, ahead of the ones waiting", async () => {
    stubDesktop();
    const [waiting] = makeRequestsMockup(NOW).approved.filter((r) => r.title === "Wild Horse Nine");
    serveRequests({
      approved: [
        waiting ?? makeAdminRequestView(),
        makeAdminRequestView({
          id: 31,
          title: "Avengers: Doomsday",
          status: "approved",
          library_id: 131,
          decided_at: Math.floor(NOW.getTime() / 1000) - 2 * 86_400,
          progress: { kind: "in_cinemas", since: NOW.toISOString() },
        }),
      ],
    });
    renderRequests();

    await screen.findByText("Avengers: Doomsday");
    expect(rowTexts("On the way")).toEqual([
      expect.stringMatching(/^Avengers: Doomsday.*In cinemasApproved 2 days ago$/),
      expect.stringMatching(/^Wild Horse Nine/),
    ]);
    expect(within(section("On the way")).queryByRole("button")).not.toBeInTheDocument();
  });

  it("shows what an approved title is doing, as served, in place of Awaiting import", async () => {
    stubDesktop();
    serveRequests();
    renderRequests();

    expect(await screen.findByText("Downloading")).toBeInTheDocument();
    expect(screen.getByText("Partly downloaded")).toBeInTheDocument();
    expect(screen.queryByText(/awaiting import/i)).not.toBeInTheDocument();
  });

  it("shows how far a download has got on a bar beside its word", async () => {
    stubDesktop();
    serveRequests();
    renderRequests();

    await screen.findByText("Wildwood");
    expect(within(rowOf("Wildwood")).getByRole("progressbar")).toHaveAttribute(
      "aria-valuenow",
      "62",
    );
    expect(within(rowOf("Andor")).queryByRole("progressbar")).not.toBeInTheDocument();
    expect(within(rowOf("Wild Horse Nine")).queryByRole("progressbar")).not.toBeInTheDocument();
  });

  it("draws a bar for a series only while it downloads", async () => {
    stubDesktop();
    const series = ({
      id,
      title,
      ready,
      download,
    }: {
      id: number;
      title: string;
      ready: number;
      download?: number;
    }) =>
      makeAdminRequestView({
        id,
        kind: "series",
        status: "approved",
        title,
        tmdb_id: null,
        tvdb_id: id,
        library_id: 100 + id,
        decided_at: 1_700_000_000 + id,
        progress: {
          kind: "episodes",
          ...makeEpisodesReady(ready, 9),
          download_progress: download ?? null,
          complete_seasons: 0,
        },
      });
    serveRequests({
      approved: [
        series({ id: 30, title: "Severance", ready: 0 }),
        series({ id: 31, title: "Slow Horses", ready: 3, download: 0.33 }),
        series({ id: 32, title: "The Promised Land", ready: 8 }),
      ],
    });
    renderRequests();

    await screen.findByText("Severance");
    expect(within(rowOf("Severance")).getByText("Searching")).toBeInTheDocument();
    expect(within(rowOf("Severance")).queryByRole("progressbar")).not.toBeInTheDocument();
    expect(within(rowOf("Slow Horses")).getByText("Downloading")).toBeInTheDocument();
    expect(within(rowOf("Slow Horses")).getByRole("progressbar")).toHaveAttribute(
      "aria-valuenow",
      "33",
    );
    const partly = within(rowOf("The Promised Land")).getByText("Partly downloaded");
    expect(partly).toHaveClass("text-status-missing");
    expect(within(rowOf("The Promised Land")).queryByRole("progressbar")).not.toBeInTheDocument();
  });

  it("lists what is gone from the library after the other completed requests", async () => {
    stubDesktop();
    const completed = ({
      id,
      title,
      daysAgo,
      progress,
    }: {
      id: number;
      title: string;
      daysAgo: number;
      progress: AdminRequestView["progress"];
    }) =>
      makeAdminRequestView({
        id,
        status: "completed",
        title,
        decided_at: Math.floor(NOW.getTime() / 1000) - daysAgo * 86_400,
        ...(progress === undefined ? {} : { progress }),
      });
    serveRequests({
      completed: [
        completed({ id: 1, title: "Steps", daysAgo: 5, progress: { kind: "gone" } }),
        completed({ id: 2, title: "Stargate", daysAgo: 20, progress: { kind: "gone" } }),
        completed({
          id: 3,
          title: "12 12 12",
          daysAgo: 30,
          progress: {
            kind: "episodes",
            ...makeEpisodesReady(1, 7),
            download_progress: null,
            complete_seasons: 0,
          },
        }),
      ],
    });
    renderRequests();

    await screen.findByText("Steps");
    expect(
      within(section("Completed"))
        .getAllByRole("listitem")
        .map((row) => [
          row.querySelector("p, a")?.textContent,
          row.querySelector('[data-visual-part="status"]')?.textContent,
        ]),
    ).toEqual([
      ["12 12 12", "1 of 7 episodes ready"],
      ["Steps", "No longer in the library"],
      ["Stargate", "No longer in the library"],
    ]);
  });

  it("follows an approved request from searching to downloading to completed without a click", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    stubDesktop();
    const wildwood = (overrides: Partial<AdminRequestView>) =>
      makeAdminRequestView({
        id: 9,
        status: "approved",
        title: "Wildwood",
        tmdb_id: 1009,
        library_id: 109,
        decided_at: Math.floor(NOW.getTime() / 1000) - 60,
        ...overrides,
      });
    const served: { approved: AdminRequestView[]; completed: AdminRequestView[] } = {
      approved: [
        wildwood({ progress: { kind: "searching", last_search_at: null, outcome: null } }),
      ],
      completed: [],
    };
    serveRequests({
      pending: [],
      declined: [],
      approved: () => HttpResponse.json(served.approved),
      completed: () => HttpResponse.json(served.completed),
    });
    renderRequests();

    expect(await screen.findByText("Searching")).toBeInTheDocument();

    served.approved = [wildwood({ progress: { kind: "downloading", progress: 0.62 } })];
    await act(() => vi.advanceTimersByTimeAsync(5_000));
    await waitFor(() =>
      expect(within(rowOf("Wildwood")).getByRole("progressbar")).toHaveAttribute(
        "aria-valuenow",
        "62",
      ),
    );
    expect(within(rowOf("Wildwood")).getByText("Downloading")).toBeInTheDocument();

    served.approved = [];
    served.completed = [
      wildwood({
        status: "completed",
        progress: { kind: "available", since: NOW.toISOString() },
      }),
    ];
    await act(() => vi.advanceTimersByTimeAsync(5_000));
    await waitFor(() =>
      expect(within(section("Completed")).getByText("Wildwood")).toBeInTheDocument(),
    );
    expect(screen.queryByRole("region", { name: "On the way" })).not.toBeInTheDocument();
  });

  it("shows the day a completed request became available", async () => {
    stubDesktop();
    serveRequests();
    renderRequests();

    const since = formatDayMonth(new Date(NOW.getTime() - 13 * 86_400_000).toISOString());
    expect(await screen.findByText(`Available since ${since}`)).toBeInTheDocument();
  });

  it("offers Search only where the last search found nothing, and confirms a grab", async () => {
    stubDesktop();
    serveRequests();
    const searched: string[] = [];
    server.use(
      http.post("/api/movies/:id/search-missing", ({ params }) => {
        searched.push(String(params.id));
        return HttpResponse.json(makeSearchMissingView({ grabbed: 1 }));
      }),
    );
    renderRequests();

    await screen.findByText("Klara and the Sun");
    const searches = within(section("On the way")).getAllByRole("button");
    expect(searches.map((button) => button.getAttribute("aria-label"))).toEqual([
      "Search for Klara and the Sun",
    ]);
    await userEvent.click(
      within(section("On the way")).getByRole("button", { name: "Search for Klara and the Sun" }),
    );

    expect(await screen.findByText("Downloading “Klara and the Sun”")).toBeInTheDocument();
    expect(searched).toEqual(["103"]);
  });

  it("re-reads the movie list and Home after a Search, as a movie page's Search does", async () => {
    stubDesktop();
    serveRequests();
    server.use(
      http.post("/api/movies/:id/search-missing", () =>
        HttpResponse.json(makeSearchMissingView({ grabbed: 1 })),
      ),
    );
    const queryClient = testQueryClient();
    queryClient.setQueryData(["movies"], []);
    queryClient.setQueryData(["home"], {});
    renderWithProviders(
      <>
        <Requests />
        <Toaster />
      </>,
      ["/"],
      { queryClient },
    );

    await userEvent.click(
      await screen.findByRole("button", { name: "Search for Klara and the Sun" }),
    );

    expect(await screen.findByText("Downloading “Klara and the Sun”")).toBeInTheDocument();
    expect(queryClient.getQueryState(["movies"])?.isInvalidated).toBe(true);
    expect(queryClient.getQueryState(["home"])?.isInvalidated).toBe(true);
  });

  it("puts a search whose every search errored under its row, with no toast", async () => {
    stubDesktop();
    serveRequests();
    server.use(
      http.post("/api/movies/:id/search-missing", () =>
        HttpResponse.json(makeSearchMissingView({ errored: 1 })),
      ),
    );
    renderRequests();

    await userEvent.click(
      await screen.findByRole("button", { name: "Search for Klara and the Sun" }),
    );

    expect(await within(rowOf("Klara and the Sun")).findByRole("alert")).toHaveTextContent(
      "The search failed.",
    );
    expect(screen.queryByText(/“Klara and the Sun”/)).not.toBeInTheDocument();
  });

  it("puts a failed search under its row, with no toast", async () => {
    stubDesktop();
    serveRequests();
    server.use(
      http.post("/api/movies/:id/search-missing", () =>
        apiError(500, "internal", "indexers unreachable"),
      ),
    );
    renderRequests();

    await userEvent.click(
      await screen.findByRole("button", { name: "Search for Klara and the Sun" }),
    );

    expect(await within(rowOf("Klara and the Sun")).findByRole("alert")).toHaveTextContent(
      "indexers unreachable",
    );
    expect(screen.queryByText(/“Klara and the Sun”/)).not.toBeInTheDocument();
  });

  it("reads Search again on the phone, as a full-width button", async () => {
    serveRequests();
    renderRequests();

    expect(
      await screen.findByRole("button", { name: "Search for Klara and the Sun" }),
    ).toHaveTextContent("Search again");
    expect(within(rowOf("Wildwood")).queryByText(/Approved/)).not.toBeInTheDocument();
  });

  it("shows the latest four completed requests with their completion dates, then all of them", async () => {
    stubDesktop();
    serveRequests();
    renderRequests();

    await screen.findByText("Ali G: Who Iz I?");
    const since = (days: number) =>
      formatDayMonth(new Date(NOW.getTime() - days * 86_400_000).toISOString());
    expect(
      within(section("Completed"))
        .getAllByRole("listitem")
        .map((row) => row.querySelector('[data-visual-part="status"]')?.textContent),
    ).toEqual([
      `Available since ${since(13)}`,
      `Available since ${since(18)} · 2 seasons`,
      `Available since ${since(25)} · 1 season`,
      `Available since ${since(32)} · 2 seasons`,
    ]);

    await userEvent.click(screen.getByRole("button", { name: "Show all 21" }));

    expect(within(section("Completed")).getAllByRole("listitem")).toHaveLength(21);
    expect(screen.queryByRole("button", { name: "Show all 21" })).not.toBeInTheDocument();
  });

  it("shows the latest two completed requests on the phone", async () => {
    serveRequests();
    renderRequests();

    await screen.findByText("Ali G: Who Iz I?");
    expect(within(section("Completed")).getAllByRole("listitem")).toHaveLength(2);
    expect(screen.getByRole("button", { name: "Show all 21" })).toBeInTheDocument();
  });

  it("has the parts its address names open, as when it is gone back to", async () => {
    serveRequests();
    renderRequests("/admin/requests?open=completed,declined");

    await screen.findByText("Ali G: Who Iz I?");
    expect(within(section("Completed")).getAllByRole("listitem")).toHaveLength(21);
    expect(within(section("Declined")).getAllByRole("listitem")).toHaveLength(2);
  });

  it("opens the declined requests from the declined link, with their reasons", async () => {
    stubDesktop();
    serveRequests();
    renderRequests();

    await userEvent.click(await screen.findByRole("button", { name: "2 declined" }));

    expect(rowTexts("Declined")).toEqual([
      expect.stringMatching(/^Mufasa: The Lion KingMovie · 2024 · samDeclined 9 days ago: We have/),
      expect.stringMatching(/^Big MouthSeries · 2017 · kimDeclined 20 days ago$/),
    ]);
  });

  it("approves a request and confirms it with a toast", async () => {
    stubDesktop();
    const mockup = serveRequests();
    let approved = false;
    server.use(
      http.post("/api/admin/requests/1/approve", () => {
        approved = true;
        return HttpResponse.json({ ...mockup.pending[0], status: "approved" });
      }),
    );
    renderRequests();

    await userEvent.click(await screen.findByRole("button", { name: "Approve The Altruists" }));

    expect(await screen.findByText("Approved The Altruists")).toBeInTheDocument();
    expect(approved).toBe(true);
  });

  it("puts a refused approval under its row, with no toast", async () => {
    stubDesktop();
    serveRequests();
    server.use(
      http.post("/api/admin/requests/1/approve", () =>
        apiError(409, "conflict", "TMDB is not configured"),
      ),
    );
    renderRequests();

    await userEvent.click(await screen.findByRole("button", { name: "Approve The Altruists" }));

    expect(await within(rowOf("The Altruists")).findByRole("alert")).toHaveTextContent(
      "TMDB is not configured",
    );
    expect(screen.queryByText("Approved The Altruists")).not.toBeInTheDocument();
  });

  it.each([
    { act: "Approve", path: "approve" },
    { act: "Decline", path: "decline" },
  ])("$act of a request that is gone says so and lets its row go", async ({ act, path }) => {
    stubDesktop();
    serveRequests();
    server.use(
      http.post(`/api/admin/requests/1/${path}`, () => {
        // What the lists answer from then on, without that request.
        serveRequests({ pending: [] });
        return apiError(404, "not_found", "not found");
      }),
    );
    renderRequests();

    await userEvent.click(await screen.findByRole("button", { name: `${act} The Altruists` }));
    if (act === "Decline") {
      const dialog = await screen.findByRole("dialog");
      await userEvent.click(within(dialog).getByRole("button", { name: "Decline" }));
    }

    expect(
      await screen.findByText("The request for The Altruists no longer exists"),
    ).toBeInTheDocument();
    await waitFor(() =>
      expect(screen.queryByRole("button", { name: `${act} The Altruists` })).toBeNull(),
    );
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("declines with a reason, and keeps a refused decline in its dialog", async () => {
    stubDesktop();
    const mockup = serveRequests();
    const bodies: unknown[] = [];
    let refuse = true;
    server.use(
      http.post("/api/admin/requests/2/decline", async ({ request }) => {
        bodies.push(await request.json());
        return refuse
          ? apiError(500, "internal", "database is locked")
          : HttpResponse.json({ ...mockup.pending[1], status: "declined" });
      }),
    );
    renderRequests();

    await userEvent.click(await screen.findByRole("button", { name: "Decline Neuromancer" }));
    const dialog = await screen.findByRole("dialog");
    await userEvent.type(within(dialog).getByLabelText("Decline reason"), "  Not here  ");
    await userEvent.click(within(dialog).getByRole("button", { name: "Decline" }));
    expect(await within(dialog).findByRole("alert")).toHaveTextContent("database is locked");

    refuse = false;
    await userEvent.click(within(dialog).getByRole("button", { name: "Decline" }));
    expect(await screen.findByText("Declined Neuromancer")).toBeInTheDocument();
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(bodies).toEqual([{ reason: "Not here" }, { reason: "Not here" }]);
  });

  it("holds the decline dialog open while the decline runs, so its refusal shows there", async () => {
    stubDesktop();
    serveRequests();
    let refuse: () => void = () => undefined;
    const refused = new Promise<void>((resolve) => {
      refuse = resolve;
    });
    server.use(
      http.post("/api/admin/requests/2/decline", async () => {
        await refused;
        return apiError(500, "internal", "database is locked");
      }),
    );
    renderRequests();

    await userEvent.click(await screen.findByRole("button", { name: "Decline Neuromancer" }));
    const dialog = await screen.findByRole("dialog");
    await userEvent.click(within(dialog).getByRole("button", { name: "Decline" }));
    await waitFor(() =>
      expect(within(dialog).getByRole("button", { name: "Declining…" })).toBeDisabled(),
    );
    await userEvent.keyboard("{Escape}");
    expect(screen.getByRole("dialog")).toBe(dialog);
    expect(within(dialog).queryByRole("button", { name: "Close" })).not.toBeInTheDocument();

    refuse();
    expect(await within(dialog).findByRole("alert")).toHaveTextContent("database is locked");
  });

  it("says nothing waits when the queue is empty, and hides every empty part", async () => {
    stubDesktop();
    serveRequests({ pending: [], approved: [], completed: [], declined: [] });
    renderRequests();

    expect(await screen.findByText("Nothing waiting for you")).toBeInTheDocument();
    await waitFor(() => expect(screen.queryAllByRole("heading", { level: 2 })).toEqual([]));
    expect(screen.queryByRole("button", { name: /declined/ })).not.toBeInTheDocument();
  });

  it("opens on what is on the way when nothing waits for the operator", async () => {
    stubDesktop();
    serveRequests({ pending: [] });
    renderRequests();

    expect(await screen.findByText("Klara and the Sun")).toBeInTheDocument();
    await screen.findByText("Ali G: Who Iz I?");
    expect(screen.getAllByRole("heading", { level: 2 }).map((h) => h.textContent)).toEqual([
      "On the way",
      "Completed",
    ]);
  });

  const failed = () => apiError(500, "internal", "database is locked");

  it.each([
    { when: "a request waits", lists: {}, sees: "The Altruists" },
    { when: "only something is on the way", lists: { pending: [] }, sees: "Klara and the Sun" },
    { when: "the waiting ones failed", lists: { pending: failed }, sees: "database is locked" },
    {
      when: "the approved ones failed",
      lists: { pending: [], approved: failed },
      sees: "database is locked",
    },
  ])("has no line under its title when $when", async ({ lists, sees }) => {
    stubDesktop();
    serveRequests(lists);
    renderRequests();

    expect(await screen.findByText(sees)).toBeInTheDocument();
    await screen.findByText("Ali G: Who Iz I?");
    const header = screen.getByRole("heading", { level: 1 }).closest("header");
    expect(header).toHaveTextContent(/^RequestsBrowse and request$/);
  });

  it("has no line under its title while the lists load", async () => {
    stubDesktop();
    serveRequests({ pending: [], approved: [] });
    renderRequests();

    expect(screen.queryByText("Nothing waiting for you")).toBeNull();
    expect(await screen.findByText("Nothing waiting for you")).toBeInTheDocument();
  });

  it("offers the household's pages in its header on the computer", async () => {
    stubDesktop();
    serveRequests();
    renderRequests();

    const link = screen.getByRole("link", { name: "Browse and request" });
    expect(link).toHaveAttribute("href", "/request/browse");
    expect(link.closest("header")).toContainElement(screen.getByRole("heading", { level: 1 }));
    await screen.findByText("The Altruists");
  });

  it("offers the household's pages in its last row on the phone", async () => {
    serveRequests();
    renderRequests();

    const declined = await screen.findByRole("button", { name: "2 declined" });
    const link = screen.getByRole("link", { name: "Browse and request" });
    expect(link).toHaveAttribute("href", "/request/browse");
    expect(link).toHaveAccessibleDescription("The pages your household uses");
    expect(declined.compareDocumentPosition(link)).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
  });

  it("is as it was left when gone back to from the household's pages", async () => {
    serveRequests();
    server.use(
      http.get("/api/me", () => HttpResponse.json(makeIdentity({ username: "owner" }))),
      http.get("/api/home", () => HttpResponse.json(makeHomeView())),
      http.get("/api/request/me", () => HttpResponse.json(makeMeResponse({ role: "admin" }))),
      http.get("/api/request/me/requests", () => HttpResponse.json([])),
      http.get("/api/request/browse/:kind", () => HttpResponse.json([])),
      ws.link(/\/ws$/).addEventListener("connection", () => undefined),
    );
    const user = userEvent.setup();
    renderWithProviders(
      <>
        <App />
        <Location />
      </>,
      ["/admin/requests"],
    );

    await user.click(await screen.findByRole("button", { name: "2 declined" }));
    await user.click(screen.getByRole("link", { name: "Browse and request" }));
    expect(await screen.findByRole("heading", { level: 1, name: "Browse" })).toBeInTheDocument();
    await user.click(screen.getByRole("link", { name: "Requests" }));

    expect(await screen.findByRole("region", { name: "Declined" })).toBeInTheDocument();
    expect(screen.getByTestId("location")).toHaveTextContent("/admin/requests?open=declined");
  });

  it("puts a failed list in its own part with Retry, the others still shown", async () => {
    stubDesktop();
    let failing = true;
    const mockup = makeRequestsMockup(NOW);
    serveRequests({
      approved: () =>
        failing ? apiError(500, "internal", "approved boom") : HttpResponse.json(mockup.approved),
    });
    renderRequests();

    const failed = await within(
      await screen.findByRole("region", { name: "On the way" }),
    ).findByRole("alert");
    expect(failed).toHaveTextContent("Couldn't load the approved requests");
    expect(failed).toHaveTextContent("approved boom");
    expect(screen.getByText("The Altruists")).toBeInTheDocument();
    expect(await screen.findByText("Ali G: Who Iz I?")).toBeInTheDocument();

    failing = false;
    await userEvent.click(within(section("On the way")).getByRole("button", { name: "Retry" }));
    expect(await screen.findByText("Klara and the Sun")).toBeInTheDocument();
  });

  it("hides the declined link while a list failed to load", async () => {
    stubDesktop();
    let failing = true;
    let declinedServed = false;
    const mockup = makeRequestsMockup(NOW);
    serveRequests({
      completed: () =>
        failing ? apiError(500, "internal", "completed boom") : HttpResponse.json(mockup.completed),
      declined: () => {
        declinedServed = true;
        return HttpResponse.json(mockup.declined);
      },
    });
    renderRequests();

    expect(await screen.findByText("completed boom")).toBeInTheDocument();
    await waitFor(() => expect(declinedServed).toBe(true));
    expect(await screen.findByText("The Altruists")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "2 declined" })).not.toBeInTheDocument();

    failing = false;
    await userEvent.click(within(section("Completed")).getByRole("button", { name: "Retry" }));
    expect(await screen.findByRole("button", { name: "2 declined" })).toBeInTheDocument();
  });

  it("says a title that left the library is not in it", async () => {
    stubDesktop();
    serveRequests({
      approved: [
        makeAdminRequestView({ id: 30, title: "Gone", status: "approved", library_id: null }),
      ],
    });
    renderRequests();

    expect(
      await within(await screen.findByRole("region", { name: "On the way" })).findByText(
        "Not in library",
      ),
    ).toBeInTheDocument();
  });

  it("links each title to its library page, only when it is in the library", async () => {
    stubDesktop();
    serveRequests({
      pending: [
        makeAdminRequestView({ id: 1, title: "Dune: Part Two", library_id: 12 }),
        makeAdminRequestView({ id: 2, title: "Untracked", library_id: null }),
      ],
    });
    renderRequests();

    expect(await screen.findByRole("link", { name: "Dune: Part Two" })).toHaveAttribute(
      "href",
      "/admin/movies/12",
    );
    expect(await screen.findByRole("link", { name: "Andor" })).toHaveAttribute(
      "href",
      "/admin/series/105",
    );
    expect(screen.queryByRole("link", { name: "Untracked" })).not.toBeInTheDocument();
  });

  it("shows a poster through the artwork proxy", async () => {
    stubDesktop();
    serveRequests({
      pending: [makeAdminRequestView({ poster_url: "https://img.example/dune2.jpg" })],
      approved: [],
      completed: [],
    });
    const { container } = renderRequests();

    await screen.findByText("Dune: Part Two");
    expect(container.querySelector("img")?.getAttribute("src")).toBe(
      `/api/artwork?url=${encodeURIComponent("https://img.example/dune2.jpg")}`,
    );
  });
});
