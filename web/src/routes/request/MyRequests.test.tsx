import { afterEach, describe, expect, it, vi } from "vitest";
import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Route, Routes } from "react-router";
import { http, HttpResponse } from "msw";

import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { apiError, makePortalRequests, makeRequestView } from "@/test/fixtures";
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
    <Routes>
      <Route path="/request/me" element={<MyRequests />} />
      <Route path="/request/browse" element={<div>Browse page</div>} />
    </Routes>,
    ["/request/me"],
  );
}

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

    expect(await screen.findByText("3 on the way")).toBeInTheDocument();
    expect(rowsOf("On the way")).toEqual([
      "WildwoodMovie · 2026Downloading, 62%",
      "Wild Horse NineMovie · 2026Waiting for digital release on 3 Dec",
      "Street FighterMovie · 2026Waiting for release, no date yet",
    ]);
    expect(rowsOf("In library")).toEqual([
      "Ali G: Who Iz I?Movie · 2026In library since 2 Nov",
      "Avatar: The Last AirbenderSeries · 2024In library since 14 Oct · 2 seasons",
    ]);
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
        progress: { kind: "seasons", complete: 1, requested: 2 },
      }),
    ]);
    renderPage();

    expect(await screen.findByText("Series · 2022 · Seasons 1 and 2")).toBeInTheDocument();
    expect(screen.getByText("1 of 2 seasons complete")).toBeInTheDocument();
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

  it("lets a request waiting for approval be cancelled", async () => {
    const user = userEvent.setup();
    let cancelled: string | null = null;
    serve([makeRequestView({ id: 7, title: "Dune: Part Two", status: "pending" })]);
    server.use(
      http.delete("/api/request/me/requests/:id", ({ params }) => {
        cancelled = String(params.id);
        return new HttpResponse(null, { status: 204 });
      }),
    );
    renderPage();

    expect(await screen.findByText("Waiting for approval")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(cancelled).toBe("7"));
  });

  it("shows a refused cancel under its row, with no toast", async () => {
    const user = userEvent.setup();
    serve([makeRequestView({ id: 7, status: "pending" })]);
    server.use(
      http.delete("/api/request/me/requests/:id", () =>
        apiError(409, "conflict", "Already approved."),
      ),
    );
    renderPage();

    await user.click(await screen.findByRole("button", { name: "Cancel" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Already approved.");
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
    fail = false;
    await user.click(within(alert).getByRole("button", { name: "Retry" }));
    expect(await screen.findByText("3 on the way")).toBeInTheDocument();
  });

  it.each(["pending", "approved"] as const)(
    "asks again within 5 s while a request is %s",
    async (status) => {
      vi.useFakeTimers({ shouldAdvanceTime: true });
      const open = serve([makeRequestView({ status, title: "Wildwood", progress: null })]);
      renderPage();
      await screen.findByText("1 on the way");

      await act(() => vi.advanceTimersByTimeAsync(5_000));

      await waitFor(() => expect(open.calls).toBe(2));
    },
  );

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
