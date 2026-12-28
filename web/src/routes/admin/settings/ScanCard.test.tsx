import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { Route, Routes } from "react-router";

import type { ScanStatusView } from "@/lib/api";
import { apiError, makeHomeView } from "@/test/fixtures";
import {
  libraryHandlers,
  makeLastScan,
  makeLibraryMockup,
  makeLibraryScanRunning,
  type LibraryMockup,
} from "@/test/library";
import { stubDesktop } from "@/test/music";
import { renderWithProviders } from "@/test/render";
import { server } from "@/test/server";
import { LibraryScanPage, ScanCard } from "@/routes/admin/settings/ScanCard";

const NOW = new Date(2026, 10, 13, 18, 0);

const NEVER_RUN: ScanStatusView = {
  state: "idle",
  total_seen: 0,
  confident: 0,
  needs_review: 0,
  no_match: 0,
  tidied_albums: 0,
  named_songs: 0,
  naming: null,
  deferred: 0,
  started_at: null,
  finished_at: null,
  error: null,
  updated_at: null,
  waiting_on: null,
  roots: [],
};

function serve(change: Partial<LibraryMockup> = {}) {
  const mockup = { ...makeLibraryMockup(NOW), ...change };
  server.use(...libraryHandlers(mockup));
  return mockup;
}

function group(): HTMLElement {
  return screen.getByRole("region", { name: "Library scan" });
}

describe("ScanCard from lg", () => {
  beforeEach(() => {
    stubDesktop();
    vi.useFakeTimers({ toFake: ["Date"], now: NOW });
  });
  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  it("heads the last scan with when it ran and how it ended, over its non-zero counts and length", async () => {
    serve();
    renderWithProviders(<ScanCard />);

    expect(await screen.findByText("Last scan Mon 2 Nov, 17:47")).toBeInTheDocument();
    expect(within(group()).getByText("Completed")).toBeInTheDocument();
    expect(
      within(group()).getByText("2,242 seen · 17 sent to review · took 1 min 28 s"),
    ).toBeInTheDocument();
    expect(within(group()).queryByText("Adopted")).toBeNull();
  });

  it.each([
    [["/mnt/media/movies"], "/mnt/media/movies was not found, so it was not scanned."],
    [
      ["/mnt/media/movies", "/mnt/media/tv"],
      "/mnt/media/movies and /mnt/media/tv were not found, so they were not scanned.",
    ],
  ])("says in red that a finished scan did not find %j", async (paths, reason) => {
    const found = makeLibraryScanRunning(NOW).roots[2];
    if (found === undefined) {
      throw new Error("the running scan has a music root");
    }
    serve({
      scan: {
        ...makeLastScan(),
        roots: [
          { ...found, walk: { phase: "finished" } },
          ...paths.map((path) => ({
            path,
            media_type: "movies" as const,
            walk: { phase: "not_found" as const },
            done: 0,
            total: 0,
          })),
        ],
      },
    });
    renderWithProviders(<ScanCard />);

    expect(await screen.findByText(reason)).toHaveClass("text-status-failed");
    expect(within(group()).getByText("Folder not found")).toBeInTheDocument();
    expect(within(group()).queryByText("Completed")).toBeNull();
  });

  it.each([
    ["not_found", "Not found, skipped"],
    ["no_access", "No access, skipped"],
  ] as const)(
    "marks a folder the running scan passed over as %s, with no bar and no count",
    async (phase, word) => {
      const running = makeLibraryScanRunning(NOW);
      serve({
        scan: {
          ...running,
          roots: [
            {
              path: "/mnt/media/movies",
              media_type: "movies",
              walk: { phase },
              done: 0,
              total: null,
            },
          ],
        },
      });
      renderWithProviders(<ScanCard />);

      expect(await screen.findByText(word)).toBeInTheDocument();
      expect(within(group()).queryByRole("progressbar")).toBeNull();
      expect(within(group()).queryByText("0 so far")).toBeNull();
    },
  );

  it("keeps the bar and count of a folder that disappeared partway", async () => {
    serve({
      scan: {
        ...makeLibraryScanRunning(NOW),
        roots: [
          {
            path: "/mnt/media/movies",
            media_type: "movies",
            walk: { phase: "not_found" },
            done: 120,
            total: 340,
          },
        ],
      },
    });
    renderWithProviders(<ScanCard />);

    expect(await screen.findByText("Disappeared during the scan")).toBeInTheDocument();
    expect(within(group()).getByText("120 of 340")).toBeInTheDocument();
    expect(within(group()).getByRole("progressbar")).toBeInTheDocument();
  });

  it("names the first folders that wait for review and leads to them through the one primary", async () => {
    serve();
    renderWithProviders(<ScanCard />);

    expect(await screen.findByText("5 folders wait for review")).toBeInTheDocument();
    expect(screen.getByText("Mushroom Jazz, Home, Liquid Spirit and 2 more")).toBeInTheDocument();
    const review = screen.getByRole("link", { name: "Review 5" });
    expect(review).toHaveAttribute("href", "/admin/library/review");
    expect(review).toHaveAttribute("data-variant", "default");
  });

  it("names every waiting folder when no more wait than it names", async () => {
    const mockup = makeLibraryMockup(NOW);
    const pending = mockup.home.attention.review_pending;
    if (pending === null) {
      throw new Error("the mockup has folders waiting for review");
    }
    serve({
      home: {
        ...mockup.home,
        attention: {
          ...mockup.home.attention,
          review_pending: { ...pending, count: 2, labels: ["Mushroom Jazz", "Home"] },
        },
      },
    });
    renderWithProviders(<ScanCard />);

    expect(await screen.findByText("Mushroom Jazz and Home")).toBeInTheDocument();
  });

  it("says the scan deletes the lesser of two copies, and starts again from the group header", async () => {
    const user = userEvent.setup();
    let posted = false;
    serve();
    server.use(
      http.get("/api/library/scan", () =>
        HttpResponse.json(posted ? makeLibraryScanRunning(NOW) : makeLastScan()),
      ),
      http.post("/api/library/scan", () => {
        posted = true;
        return HttpResponse.json(makeLibraryScanRunning(NOW));
      }),
    );
    renderWithProviders(<ScanCard />);

    expect(
      await screen.findByText(
        "Adds what is already in your folders. Where it finds two copies of the same track, movie or episode, it keeps the better one and deletes the other for good.",
      ),
    ).toBeInTheDocument();
    const again = await screen.findByRole("button", { name: "Scan again" });
    expect(again).toHaveAttribute("data-variant", "outline");
    await user.click(again);

    expect(await screen.findByText("Scanning since 17:54")).toBeInTheDocument();
    expect(posted).toBe(true);
    expect(screen.queryByRole("button", { name: "Scan again" })).not.toBeInTheDocument();
  });

  it("re-reads the status when a start meets a scan already running", async () => {
    const user = userEvent.setup();
    let gets = 0;
    serve();
    server.use(
      http.get("/api/library/scan", () => {
        gets += 1;
        return HttpResponse.json(gets > 1 ? makeLibraryScanRunning(NOW) : makeLastScan());
      }),
      http.post("/api/library/scan", () => apiError(409, "conflict", "a scan is already running")),
    );
    renderWithProviders(<ScanCard />);

    await user.click(await screen.findByRole("button", { name: "Scan again" }));

    expect(await screen.findByText("Scanning since 17:54")).toBeInTheDocument();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("shows a failed start in the group", async () => {
    const user = userEvent.setup();
    serve();
    server.use(
      http.post("/api/library/scan", () => apiError(500, "internal", "the scan could not start")),
    );
    renderWithProviders(<ScanCard />);

    await user.click(await screen.findByRole("button", { name: "Scan again" }));

    expect(await within(group()).findByRole("alert")).toHaveTextContent("the scan could not start");
  });

  it("draws a running scan: since when, each root folder's walk and bar, the counts so far and what it waits for", async () => {
    serve({ scan: makeLibraryScanRunning(NOW) });
    renderWithProviders(<ScanCard />);

    expect(await screen.findByText("Scanning since 17:54")).toBeInTheDocument();
    expect(screen.getByText("6 min so far · you can review while it runs")).toBeInTheDocument();
    expect(screen.getByText("0 of 49")).toBeInTheDocument();
    expect(screen.getByText("1,312 of 3,101")).toBeInTheDocument();
    expect(screen.getAllByText("Waiting for a TMDB API key")).toHaveLength(2);
    expect(screen.getByText("Scanning · 42%")).toBeInTheDocument();
    expect(screen.getByRole("progressbar", { name: "/music, 1,312 of 3,101" })).toHaveAttribute(
      "aria-valuenow",
      "42",
    );
    expect(screen.getByText("1,288")).toBeInTheDocument();
    const key = screen.getByRole("link", { name: "Add TMDB key" });
    expect(key).toHaveAttribute("href", "/admin/settings/plex#metadata");
    expect(
      key.compareDocumentPosition(screen.getByText("0 of 49")) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
    expect(screen.queryByText(/movie library disabled/)).not.toBeInTheDocument();
    expect(screen.queryByText("Deferred")).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Scan again" })).not.toBeInTheDocument();
    expect(screen.queryByText(/^Adds what is already in your folders/)).not.toBeInTheDocument();
  });

  it("counts nothing yet with no counter, and names the source that does not answer", async () => {
    const waiting = { phase: "waiting", waiting_for: null } as const;
    const root = (path: string, media_type: "movies" | "music") =>
      ({ path, media_type, walk: waiting, done: 0, total: 3 }) as const;
    serve({
      scan: {
        ...makeLibraryScanRunning(NOW),
        total_seen: 0,
        confident: 0,
        needs_review: 0,
        no_match: 0,
        roots: [root("/movies", "movies"), root("/music", "music")],
      },
    });
    renderWithProviders(<ScanCard />);

    expect(await screen.findByText("Waiting for TMDB to answer")).toBeInTheDocument();
    expect(screen.getByText("Waiting for MusicBrainz to answer")).toBeInTheDocument();
    for (const label of ["Seen", "Adopted", "Sent to review", "No match"]) {
      expect(screen.queryByText(label)).not.toBeInTheDocument();
    }
    expect(screen.queryByRole("link", { name: /^Add / })).not.toBeInTheDocument();
  });

  it("shows below the folders how far the writing of names into songs has got", async () => {
    serve({ scan: { ...makeLibraryScanRunning(NOW), naming: { done: 4210, total: 30_052 } } });
    renderWithProviders(<ScanCard />);

    const line = await screen.findByText("Writing names into songs");
    expect(
      screen.getByText("1,312 of 3,101").compareDocumentPosition(line) &
        Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
    expect(screen.getByText("4,210 of 30,052")).toBeInTheDocument();
    expect(screen.getByText("14%")).toBeInTheDocument();
    expect(
      screen.getByRole("progressbar", { name: "Writing names into songs, 4,210 of 30,052" }),
    ).toHaveAttribute("aria-valuenow", "14");
  });

  it("draws no bar and no figure for the names while no song is due", async () => {
    const running = makeLibraryScanRunning(NOW);
    serve({ scan: { ...running, roots: [], naming: { done: 0, total: 0 } } });
    renderWithProviders(<ScanCard />);

    expect(await screen.findByText("Writing names into songs")).toBeInTheDocument();
    expect(within(group()).queryByRole("progressbar")).toBeNull();
    expect(within(group()).queryByText(/%|0 of 0/)).toBeNull();
  });

  it("says nothing of the names while the running scan does not write them", async () => {
    serve({ scan: makeLibraryScanRunning(NOW) });
    renderWithProviders(<ScanCard />);

    await screen.findByText("Scanning since 17:54");
    expect(screen.queryByText("Writing names into songs")).toBeNull();
  });

  it("says a failed scan failed, with its reason", async () => {
    serve({ scan: { ...makeLastScan(), state: "failed", error: "a root folder went offline" } });
    renderWithProviders(<ScanCard />);

    expect(await within(group()).findByText("Failed")).toBeInTheDocument();
    expect(
      within(group()).getByText("The scan failed: a root folder went offline"),
    ).toBeInTheDocument();
    expect(within(group()).getByRole("button", { name: "Scan again" })).toBeEnabled();
  });

  it("offers the first scan when none has run, with nothing waiting", async () => {
    serve({ scan: NEVER_RUN, home: makeHomeView() });
    renderWithProviders(<ScanCard />);

    expect(await screen.findByText("No scan has run yet")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Scan my library" })).toBeEnabled();
    expect(screen.queryByText(/wait for review/)).not.toBeInTheDocument();
    expect(screen.queryByText("Seen")).not.toBeInTheDocument();
  });

  it("shows a status it cannot read where the scan would be", async () => {
    serve();
    server.use(http.get("/api/library/scan", () => apiError(500, "internal", "status unreadable")));
    renderWithProviders(<ScanCard />);

    expect(await within(group()).findByRole("alert")).toHaveTextContent("status unreadable");
  });

  it("exposes no path input anywhere", async () => {
    serve();
    renderWithProviders(<ScanCard />);
    await screen.findByText("Last scan Mon 2 Nov, 17:47");
    expect(screen.queryByRole("textbox")).not.toBeInTheDocument();
  });
});

describe("LibraryScanPage below lg", () => {
  beforeEach(() => {
    vi.useFakeTimers({ toFake: ["Date"], now: NOW });
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  function renderPage() {
    return renderWithProviders(
      <Routes>
        <Route path="/admin/settings/library/scan" element={<LibraryScanPage />} />
      </Routes>,
      ["/admin/settings/library/scan"],
    );
  }

  it("pushes the scan on its own page: the last run's row, the review waiting, Review and Scan again", async () => {
    serve();
    renderPage();

    expect(
      await screen.findByRole("heading", { level: 1, name: "Library scan" }),
    ).toBeInTheDocument();
    expect(screen.getByRole("link", { name: "Library" })).toHaveAttribute(
      "href",
      "/admin/settings/library",
    );
    expect(await screen.findByText("Last scan 2 Nov")).toBeInTheDocument();
    expect(
      screen.getByText("2,242 seen · 17 sent to review · took 1 min 28 s"),
    ).toBeInTheDocument();
    expect(screen.getByText("Mushroom Jazz, Home, Liquid Spirit and 2 more")).toBeInTheDocument();
    expect(screen.queryByText(/decided since/)).not.toBeInTheDocument();
    expect(screen.getByRole("link", { name: "Review 5 folders" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Scan again" })).toBeInTheDocument();
  });

  it("shows how far a running scan's writing of names into songs has got", async () => {
    serve({ scan: { ...makeLibraryScanRunning(NOW), naming: { done: 4210, total: 30_052 } } });
    renderPage();

    expect(await screen.findByText("Writing names into songs")).toBeInTheDocument();
    expect(screen.getByText("4,210 of 30,052")).toBeInTheDocument();
    expect(screen.getByText("14%")).toBeInTheDocument();
  });

  it("starts a scan from its full-width button", async () => {
    const user = userEvent.setup();
    let posted = false;
    serve();
    server.use(
      http.post("/api/library/scan", () => {
        posted = true;
        return HttpResponse.json(makeLibraryScanRunning(NOW));
      }),
    );
    renderPage();

    await user.click(await screen.findByRole("button", { name: "Scan again" }));

    await waitFor(() => expect(posted).toBe(true));
    expect(await screen.findByText("Scanning since 17:54")).toBeInTheDocument();
  });
});
