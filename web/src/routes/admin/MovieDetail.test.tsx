import { describe, expect, it, vi } from "vitest";
import type { QueryClient } from "@tanstack/react-query";
import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Route, Routes } from "react-router";
import { http, HttpResponse } from "msw";
import { Toaster } from "sonner";

import type { AcquisitionStatusView, MovieHistoryView, MovieView } from "@/lib/api";
import { formatDayMonth } from "@/lib/format";
import { invalidateLibrary } from "@/lib/ws";
import { headerActions, PLEX_LISTING, servePlexLink } from "@/test/plex";
import { server } from "@/test/server";
import {
  clientHoldingHome,
  renderWithProviders,
  staleHomeReads,
  testQueryClient,
} from "@/test/render";
import {
  HD_ENGLISH,
  MOVIES_ROOT_FOLDER,
  apiError,
  makeAcquisitionStatus,
  makeMovie,
  makeReleaseSearch,
  makeReleaseView,
  makeSearchMissingView as tally,
  makeWildHorseNineMockup,
  makeWildwoodMockup,
} from "@/test/fixtures";
import { htmlElement, renderMusicInShell, stubDesktop } from "@/test/music";
import { Where } from "@/test/where";
import { MovieDetail } from "@/routes/admin/MovieDetail";

const NOW = new Date();
const WILDWOOD = makeWildwoodMockup(NOW);
const HORSE = makeWildHorseNineMockup(NOW);

function serveMovie({
  movie = WILDWOOD.movie,
  acquisition = WILDWOOD.acquisition,
  history = WILDWOOD.history,
}: {
  movie?: MovieView;
  acquisition?: AcquisitionStatusView | (() => Response);
  history?: MovieHistoryView[];
} = {}) {
  const reads = { movie: 0, acquisition: 0, history: 0 };
  server.use(
    http.get(`/api/movies/${movie.id}`, () => {
      reads.movie += 1;
      return HttpResponse.json(movie);
    }),
    http.get(`/api/movies/${movie.id}/acquisition`, () => {
      reads.acquisition += 1;
      return typeof acquisition === "function" ? acquisition() : HttpResponse.json(acquisition);
    }),
    http.get(`/api/movies/${movie.id}/history`, () => {
      reads.history += 1;
      return HttpResponse.json(history);
    }),
    http.get(`/api/movies/${movie.id}/files`, () => HttpResponse.json([])),
    http.get("/api/quality-profiles", () => HttpResponse.json([HD_ENGLISH])),
    http.get("/api/root-folders", () => HttpResponse.json([MOVIES_ROOT_FOLDER])),
    http.get("/api/webhooks-settings", () =>
      HttpResponse.json({
        allow_private: false,
        episode_sync_horizon_secs: 86_400,
        import_poll_secs: 60,
        rss_min_recheck_secs: 4 * 3600,
        rss_sync_secs: 900,
      }),
    ),
  );
  return reads;
}

function renderMovie(id = WILDWOOD.movie.id, queryClient?: QueryClient) {
  return renderWithProviders(
    <>
      <Routes>
        <Route path="/admin/movies/:id" element={<MovieDetail />} />
        <Route path="/admin/movies" element={<p>Movies list</p>} />
      </Routes>
      <Where />
      <Toaster />
    </>,
    [`/admin/movies/${id}`],
    queryClient === undefined ? {} : { queryClient },
  );
}

async function loaded(title = WILDWOOD.movie.title) {
  return screen.findByRole("heading", { level: 1, name: title });
}

function rowButtons(): string[] {
  return within(screen.getByRole("banner"))
    .getAllByRole("button")
    .map((button) => button.getAttribute("aria-label") ?? button.textContent ?? "");
}

const HELD = {
  state: "available",
  quality: "BluRay1080p",
  last_imported_at: "2026-11-01T12:00:00Z",
} as const;

describe("MovieDetail header", () => {
  it("names the movie, its year, genre and profile, and says both releases found are blocklisted", async () => {
    // Between the movie's search at 10:12 and its next at 14:12.
    vi.useFakeTimers({ toFake: ["Date"], now: new Date(NOW).setHours(11, 0) });
    stubDesktop();
    serveMovie();
    renderMovie();

    await loaded();
    const header = screen.getByRole("banner");
    expect(await within(header).findByText("2026 · Animation · HD English")).toBeInTheDocument();
    expect(within(header).getByText("Both releases found are blocklisted")).toBeInTheDocument();
    expect(
      within(header).getByText("Searched today at 10:12 · next search 14:12"),
    ).toBeInTheDocument();
    expect(within(header).getByRole("link", { name: "Movies" })).toHaveAttribute(
      "href",
      "/admin/movies",
    );
  });

  it("says on the phone what the movie waits for and when its search starts", async () => {
    serveMovie(HORSE);
    renderMovie(HORSE.movie.id);

    await loaded(HORSE.movie.title);
    const opens = formatDayMonth(HORSE.movie.release_gate?.opens_at ?? "");
    expect(screen.getByText(`Waiting for the digital release on ${opens}`)).toBeInTheDocument();
    expect(
      await within(screen.getByRole("banner")).findByText("2026 · 1 h 57 min · HD English"),
    ).toBeInTheDocument();
    expect(
      await screen.findByText(`Searching starts on ${opens}, then every 4 hours.`),
    ).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Search now" })).not.toBeInTheDocument();
  });

  it.each([
    ["at its best quality", HELD],
    ["downloading", { state: "downloading" as const }],
    ["not monitored", { state: "missing" as const, monitored: false }],
  ])("draws no search button on a movie %s", async (_, fields) => {
    stubDesktop();
    serveMovie({ movie: { ...WILDWOOD.movie, ...fields, next_search_at: null } });
    renderMovie();

    await loaded();
    expect(rowButtons()).toEqual(["Find releases", "More movie actions"]);
  });

  it("offers Search now on a held movie sought for a better copy", async () => {
    stubDesktop();
    serveMovie({ movie: { ...WILDWOOD.movie, ...HELD } });
    renderMovie();

    await loaded();
    expect(rowButtons()).toEqual(["Search now", "Find releases", "More movie actions"]);
  });

  it("holds Find releases in the phone menu while Search now is drawn", async () => {
    serveMovie();
    server.use(
      http.post(`/api/movies/${WILDWOOD.movie.id}/search`, () =>
        HttpResponse.json(makeReleaseSearch([])),
      ),
      http.get("/api/indexers", () => HttpResponse.json([])),
    );
    renderMovie();

    await loaded();
    expect(rowButtons()).toEqual(["Search now", "More movie actions"]);
    await userEvent.click(screen.getByRole("button", { name: "More movie actions" }));
    expect((await screen.findAllByRole("menuitem")).map((item) => item.textContent)).toEqual([
      "Find releases",
      "Edit",
      "Stop monitoring",
      "Refresh metadata",
      "Delete movie",
    ]);
    await userEvent.click(screen.getByRole("menuitem", { name: "Find releases" }));

    expect(await screen.findByRole("dialog", { name: "Releases" })).toBeInTheDocument();
  });

  it("leads the phone row with Find releases without Search now, and leaves it out of the menu", async () => {
    serveMovie(HORSE);
    renderMovie(HORSE.movie.id);

    await loaded(HORSE.movie.title);
    expect(rowButtons()).toEqual(["Find releases", "More movie actions"]);
    expect(screen.getByRole("button", { name: "Find releases" })).toHaveClass("h-11", "flex-1");
    await userEvent.click(screen.getByRole("button", { name: "More movie actions" }));
    expect((await screen.findAllByRole("menuitem"))[0]).toHaveTextContent("Edit");
  });

  it("sets the phone title at the section size and its sentence at 16 px medium", async () => {
    serveMovie(HORSE);
    renderMovie(HORSE.movie.id);

    expect(await loaded(HORSE.movie.title)).toHaveClass("max-lg:text-section");
    const opens = formatDayMonth(HORSE.movie.release_gate?.opens_at ?? "");
    expect(screen.getByText(`Waiting for the digital release on ${opens}`)).toHaveClass(
      "text-body-m",
      "font-medium",
    );
  });

  it("sets the desktop sentence 4 px lower in medium, and each section 12 px over its card", async () => {
    stubDesktop();
    serveMovie();
    renderMovie();

    await loaded();
    const sentence = screen.getByText("Both releases found are blocklisted");
    expect(sentence).toHaveClass("font-medium");
    expect(sentence.parentElement).toHaveClass("lg:mt-3");
    expect(screen.getByRole("heading", { name: "File" }).parentElement).toHaveClass("lg:mb-3");
  });

  it("promises no automatic search for an unmonitored movie held for its release", async () => {
    serveMovie({ ...HORSE, movie: { ...HORSE.movie, monitored: false } });
    renderMovie(HORSE.movie.id);

    await loaded(HORSE.movie.title);
    const opens = formatDayMonth(HORSE.movie.release_gate?.opens_at ?? "");
    expect(screen.getByText("Not monitored")).toBeInTheDocument();
    expect(
      screen.getByText(`Out on ${opens}. Cider won't search for it while it is not monitored.`),
    ).toBeInTheDocument();
    expect(screen.queryByText(/^Searching starts on/)).toBeNull();
  });

  it.each([
    [HELD, "Available in Blu-ray 1080p"],
    [
      { state: "missing" as const, last_outcome: null, last_search_at: null, next_search_at: null },
      "Not searched yet",
    ],
    [
      {
        state: "missing" as const,
        last_outcome: {
          since: NOW.toISOString(),
          season_pack: false,
          result: { reason: "no_results" as const },
        },
      },
      "Nothing found",
    ],
    [
      {
        state: "upcoming" as const,
        release_gate: { release: null, opens_at: null },
      },
      "Waiting for a release date",
    ],
    [{ state: "missing" as const, monitored: false }, "No file"],
  ])("words the movie's state from what is served: %o", async (fields, sentence) => {
    stubDesktop();
    serveMovie({ movie: { ...WILDWOOD.movie, ...fields }, acquisition: makeAcquisitionStatus() });
    renderMovie();

    await loaded();
    expect(within(screen.getByRole("banner")).getByText(sentence)).toBeInTheDocument();
  });

  it("says when a failed grab holds the search back", async () => {
    stubDesktop();
    serveMovie({
      acquisition: makeAcquisitionStatus({
        gates: [
          {
            kind: "failure_backoff",
            consecutive_failures: 2,
            last_failed_at: NOW.toISOString(),
            until: new Date(NOW.getFullYear(), NOW.getMonth(), NOW.getDate(), 18, 30).toISOString(),
          },
        ],
      }),
    });
    renderMovie();

    expect(await screen.findByText("Its grab failed twice in a row")).toBeInTheDocument();
    expect(screen.getByText("Next try 18:30")).toBeInTheDocument();
  });

  it("runs Search now and confirms it in a toast", async () => {
    stubDesktop();
    serveMovie();
    server.use(
      http.post(`/api/movies/${WILDWOOD.movie.id}/search-missing`, () =>
        HttpResponse.json(tally({ grabbed: 1 })),
      ),
    );
    renderMovie();

    await loaded();
    await userEvent.click(screen.getByRole("button", { name: "Search now" }));

    expect(await screen.findByText("Downloading “Wildwood”")).toBeInTheDocument();
  });

  it("names the better copy a held movie's Search now looks for", async () => {
    stubDesktop();
    serveMovie({ movie: { ...WILDWOOD.movie, ...HELD }, acquisition: makeAcquisitionStatus() });
    server.use(
      http.post(`/api/movies/${WILDWOOD.movie.id}/search-missing`, () =>
        HttpResponse.json(tally()),
      ),
    );
    renderMovie();

    await loaded();
    await userEvent.click(screen.getByRole("button", { name: "Search now" }));

    expect(await screen.findByText("No better copy of “Wildwood” found")).toBeInTheDocument();
  });

  it("shows a failed Search now under the header, not in a toast", async () => {
    stubDesktop();
    serveMovie();
    server.use(
      http.post(`/api/movies/${WILDWOOD.movie.id}/search-missing`, () =>
        HttpResponse.json(tally({ errored: 1 })),
      ),
    );
    renderMovie();

    await loaded();
    await userEvent.click(screen.getByRole("button", { name: "Search now" }));

    expect(await screen.findByRole("alert")).toHaveTextContent("The search failed.");
  });

  it("opens Find releases on the movie's own search", async () => {
    stubDesktop();
    const searched = vi.fn();
    serveMovie();
    server.use(
      http.post(`/api/movies/${WILDWOOD.movie.id}/search`, () => {
        searched();
        return HttpResponse.json(makeReleaseSearch([]));
      }),
      http.get("/api/indexers", () => HttpResponse.json([])),
    );
    renderMovie();

    await loaded();
    await userEvent.click(screen.getByRole("button", { name: "Find releases" }));

    expect(await screen.findByRole("dialog")).toHaveTextContent("Wildwood · 2026");
    await waitFor(() => expect(searched).toHaveBeenCalledOnce());
  });

  it.each([
    ["WebDl2160p", "A copy you pick replaces your WEB-DL 2160p."],
    ["Unknown", "A copy you pick replaces your file."],
    [null, null],
  ])("says what a pick replaces: a held file of quality %s", async (quality, line) => {
    stubDesktop();
    serveMovie({
      movie: {
        ...WILDWOOD.movie,
        quality,
        last_imported_at: quality === null ? null : NOW.toISOString(),
      },
    });
    server.use(
      http.post(`/api/movies/${WILDWOOD.movie.id}/search`, () =>
        HttpResponse.json(makeReleaseSearch([makeReleaseView()])),
      ),
      http.get("/api/indexers", () => HttpResponse.json([])),
    );
    renderMovie();

    await loaded();
    await userEvent.click(screen.getByRole("button", { name: "Find releases" }));

    const dialog = await screen.findByRole("dialog");
    await within(dialog).findByText("1 release");
    expect(within(dialog).queryByText(/replaces/)?.textContent ?? null).toBe(line);
  });

  it("switches monitoring off from the menu", async () => {
    stubDesktop();
    const patches: unknown[] = [];
    serveMovie();
    server.use(
      http.patch(`/api/movies/${WILDWOOD.movie.id}`, async ({ request }) => {
        patches.push(await request.json());
        return HttpResponse.json({ ...WILDWOOD.movie, monitored: false });
      }),
    );
    renderMovie();

    await loaded();
    await userEvent.click(screen.getByRole("button", { name: "More movie actions" }));
    await userEvent.click(screen.getByRole("menuitem", { name: "Stop monitoring" }));

    await waitFor(() => expect(patches).toEqual([{ monitored: false }]));
  });

  it("deletes the movie from its menu and returns to the list", async () => {
    stubDesktop();
    serveMovie();
    server.use(
      http.delete(
        `/api/movies/${WILDWOOD.movie.id}`,
        () => new HttpResponse(null, { status: 204 }),
      ),
    );
    renderMovie();

    await loaded();
    await userEvent.click(screen.getByRole("button", { name: "More movie actions" }));
    await userEvent.click(screen.getByRole("menuitem", { name: "Delete movie" }));
    await userEvent.click(await screen.findByRole("button", { name: "Delete movie" }));

    expect(await screen.findByText("Movies list")).toBeInTheDocument();
  });

  it("reads nothing of a deleted movie again, and marks Home and the calendar stale", async () => {
    stubDesktop();
    const reads = serveMovie();
    let readsAtDelete: typeof reads | null = null;
    server.use(
      http.delete(`/api/movies/${WILDWOOD.movie.id}`, () => {
        readsAtDelete = { ...reads };
        return new HttpResponse(null, { status: 204 });
      }),
    );
    const queryClient = clientHoldingHome();
    renderMovie(WILDWOOD.movie.id, queryClient);

    await loaded();
    await userEvent.click(screen.getByRole("button", { name: "More movie actions" }));
    await userEvent.click(screen.getByRole("menuitem", { name: "Delete movie" }));
    await userEvent.click(await screen.findByRole("button", { name: "Delete movie" }));
    await screen.findByText("Movies list");
    await screen.findByText(`Deleted “${WILDWOOD.movie.title}”`);

    expect({ reads, stale: staleHomeReads(queryClient) }).toEqual({
      reads: readsAtDelete,
      stale: { home: true, calendar: true },
    });
  });

  it("opens the delete dialog without reading the movie's files", async () => {
    stubDesktop();
    serveMovie();
    const files = { reads: 0 };
    server.use(
      http.get(`/api/movies/${WILDWOOD.movie.id}/files`, () => {
        files.reads += 1;
        return HttpResponse.json([]);
      }),
    );
    renderMovie();

    await loaded();
    await userEvent.click(screen.getByRole("button", { name: "More movie actions" }));
    await userEvent.click(screen.getByRole("menuitem", { name: "Delete movie" }));
    const dialog = await screen.findByRole("dialog", { name: `Delete ${WILDWOOD.movie.title}?` });
    await within(dialog).findByRole("checkbox");

    expect(files.reads).toBe(0);
  });

  it("edits the placement with no search choice, showing a refused save in the dialog", async () => {
    stubDesktop();
    serveMovie();
    server.use(
      http.patch(`/api/movies/${WILDWOOD.movie.id}`, () =>
        apiError(400, "bad_request", "Unknown root folder."),
      ),
    );
    renderMovie();

    await loaded();
    await userEvent.click(screen.getByRole("button", { name: "More movie actions" }));
    await userEvent.click(screen.getByRole("menuitem", { name: "Edit" }));
    const dialog = await screen.findByRole("dialog");
    expect(within(dialog).queryByText("Start searching")).not.toBeInTheDocument();
    await userEvent.click(within(dialog).getByRole("button", { name: "Save" }));

    expect(await within(dialog).findByRole("alert")).toHaveTextContent("Unknown root folder.");
  });
});

describe("MovieDetail sections", () => {
  it("names each blocklisted release and why, and unblocks one", async () => {
    stubDesktop();
    const unblocked: string[] = [];
    serveMovie();
    server.use(
      http.delete("/api/blocklist/:releaseId", ({ params }) => {
        unblocked.push(String(params.releaseId));
        return new HttpResponse(null, { status: 204 });
      }),
    );
    renderMovie();

    await loaded();
    const flux = WILDWOOD.acquisition.blocklisted[0]?.release_title ?? "";
    const unblock = await screen.findByRole("button", { name: `Unblock ${flux}` });
    const row = htmlElement(unblock.closest("li"));
    expect(row).toHaveTextContent("Stopped moving · The Pirate Bay");
    expect(screen.getByRole("link", { name: "Open blocklist" })).toHaveAttribute(
      "href",
      "/admin/settings/blocklist",
    );
    await userEvent.click(unblock);

    expect(await screen.findByText(`Unblocked ${flux}`)).toBeInTheDocument();
    expect(unblocked).toEqual(["rid-1"]);
  });

  it("links the blocklist for the releases past the ones it lists", async () => {
    stubDesktop();
    serveMovie({ acquisition: { ...WILDWOOD.acquisition, blocklisted_total: 12 } });
    renderMovie();

    await loaded();
    const more = await screen.findByRole("link", { name: "10 more on the blocklist" });
    expect(more).toHaveAttribute("href", "/admin/settings/blocklist");
  });

  it("shows a refused unblock under its release", async () => {
    stubDesktop();
    serveMovie();
    server.use(
      http.delete("/api/blocklist/:releaseId", () =>
        apiError(404, "not_found", "Not on the blocklist."),
      ),
    );
    renderMovie();

    await loaded();
    const flux = WILDWOOD.acquisition.blocklisted[0]?.release_title ?? "";
    const unblock = await screen.findByRole("button", { name: `Unblock ${flux}` });
    const row = htmlElement(unblock.closest("li"));
    await userEvent.click(unblock);

    expect(await within(row).findByRole("alert")).toHaveTextContent("Not on the blocklist.");
  });

  it("counts what is blocked in one row for a movie that has its file, and lists none", async () => {
    stubDesktop();
    serveMovie({
      movie: { ...WILDWOOD.movie, title: "Dune: Part Two", last_imported_at: NOW.toISOString() },
      acquisition: { ...WILDWOOD.acquisition, blocklisted_total: 6 },
    });
    renderMovie();

    await loaded("Dune: Part Two");
    const row = await screen.findByRole("link", { name: "6 releases blocked" });
    expect(row).toHaveAttribute("href", "/admin/settings/blocklist?q=Dune%3A+Part+Two");
    expect(screen.queryByRole("heading", { name: /^Blocklisted/ })).toBeNull();
    expect(screen.queryByRole("button", { name: /^Unblock/ })).toBeNull();
  });

  it.each([
    [1, "1 release blocked"],
    [0, null],
  ])("reads %i blocked releases of a held movie as %s", async (total, words) => {
    const reads = serveMovie({
      movie: { ...WILDWOOD.movie, last_imported_at: NOW.toISOString() },
      acquisition: { ...WILDWOOD.acquisition, blocklisted: [], blocklisted_total: total },
    });
    renderMovie();

    await screen.findByRole("button", { name: "4 earlier events" });
    await waitFor(() => expect(reads.acquisition).toBe(1));
    await waitFor(() =>
      expect(screen.queryByText(/releases? blocked$/)?.textContent ?? null).toBe(words),
    );
  });

  it("lists the newest four history events, then opens the earlier ones", async () => {
    stubDesktop();
    serveMovie();
    renderMovie();

    await loaded();
    const button = await screen.findByRole("button", { name: "4 earlier events" });
    const list = htmlElement(button.parentElement);
    const rows = within(list).getAllByRole("listitem");
    expect(rows.map((row) => row.firstElementChild?.nextElementSibling?.textContent)).toEqual([
      "FailedStopped moving",
      "GrabbedWildwood.2026.1080p.AMZN.WEB-DL.DDP5.1.H.264-FLUX",
      "FailedStopped moving",
      "GrabbedWildwood.2026.1080p.AMZN.WEB-DL.DDP5.1.H.264-FLUX",
    ]);
    await userEvent.click(button);
    expect(within(list).getAllByRole("listitem")).toHaveLength(8);
  });

  it("says so when nothing has been grabbed or imported yet", async () => {
    serveMovie(HORSE);
    renderMovie(HORSE.movie.id);

    expect(
      await screen.findByText("Nothing has been grabbed or imported for this movie yet."),
    ).toBeInTheDocument();
    expect(screen.getByText("No file yet")).toBeInTheDocument();
  });

  it("lists the release dates and what cider wants, with the folder and links", async () => {
    stubDesktop();
    serveMovie();
    renderMovie();

    await loaded();
    const movie = WILDWOOD.movie;
    const facts = await screen.findByText("WEB-DL 1080p · English");
    const details = htmlElement(facts.closest("dl"));
    expect(details).toHaveTextContent("Quality profileHD English");
    expect(details).toHaveTextContent("Folder/library/movies");
    expect(details).toHaveTextContent(`Added${formatDayMonth(movie.added_at)}`);
    expect(within(details).getByRole("link", { name: "IMDb" })).toHaveAttribute(
      "href",
      `https://www.imdb.com/title/${movie.imdb_id ?? ""}`,
    );
    const dates = htmlElement(screen.getByText("In cinemas").closest("dl"));
    expect(dates).toHaveTextContent(
      `In cinemas${formatDayMonth(movie.in_cinemas_at ?? "")}Digital${formatDayMonth(
        movie.digital_release_at ?? "",
      )}Physical${formatDayMonth(movie.physical_release_at ?? "")}`,
    );
  });

  it("shows a failed read of the quality profiles with Retry where the details go", async () => {
    stubDesktop();
    serveMovie();
    server.use(
      http.get("/api/quality-profiles", () => apiError(500, "internal", "profiles unreadable")),
    );
    renderMovie();

    await loaded();
    expect(await screen.findByText("profiles unreadable")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Retry" })).toBeInTheDocument();
    expect(screen.queryByText("…")).toBeNull();
  });

  it("shows a failed read of the search cadence with Retry under the header", async () => {
    serveMovie(HORSE);
    server.use(
      http.get("/api/webhooks-settings", () => apiError(500, "internal", "settings unreadable")),
    );
    renderMovie(HORSE.movie.id);

    await loaded(HORSE.movie.title);
    expect(await screen.findByText("settings unreadable")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Retry" })).toBeInTheDocument();
  });

  it("clamps About to three lines until More opens it", async () => {
    serveMovie(HORSE);
    renderMovie(HORSE.movie.id);

    const about = await screen.findByText(/^Shortly before the 1973 Chilean coup/);
    expect(about).toHaveClass("line-clamp-3");
    await userEvent.click(screen.getByRole("button", { name: "More" }));
    expect(about).not.toHaveClass("line-clamp-3");
  });

  it("lists the movie's file and deletes it from its row", async () => {
    stubDesktop();
    const movie = makeMovie({
      id: 5,
      title: "The Odyssey",
      state: "available",
      quality: "WebDl1080p",
      last_imported_at: "2026-10-09T12:00:00Z",
    });
    serveMovie({ movie, acquisition: makeAcquisitionStatus({ verdict: "complete" }), history: [] });
    server.use(
      http.get("/api/movies/5/files", () =>
        HttpResponse.json([
          {
            id: 9,
            movie_id: 5,
            path: "/library/movies/The Odyssey (2026)/The Odyssey (2026) WEBDL-1080p.mkv",
            quality: "WebDl1080p",
            size_bytes: 6.3e9,
            added_at: "2026-10-09T12:00:00Z",
          },
        ]),
      ),
    );
    renderMovie(5);

    await loaded("The Odyssey");
    const name = "The Odyssey (2026) WEBDL-1080p.mkv";
    const row = htmlElement((await screen.findByText(name)).closest("li"));
    expect(row).toHaveTextContent("WEB-DL 1080p · 6.3 GB · imported 9 Oct");
    await userEvent.click(within(row).getByRole("button", { name: `Delete ${name}` }));
    expect(await screen.findByRole("dialog")).toHaveTextContent("Delete this file?");
  });

  it("marks Home and the calendar stale once a file delete went through", async () => {
    stubDesktop();
    const movie = makeMovie({
      id: 5,
      title: "The Odyssey",
      state: "available",
      quality: "WebDl1080p",
      last_imported_at: "2026-10-09T12:00:00Z",
    });
    const path = "/library/movies/The Odyssey (2026)/The Odyssey (2026) WEBDL-1080p.mkv";
    serveMovie({ movie, acquisition: makeAcquisitionStatus({ verdict: "complete" }), history: [] });
    server.use(
      http.get("/api/movies/5/files", () =>
        HttpResponse.json([
          {
            id: 9,
            movie_id: 5,
            path,
            quality: "WebDl1080p",
            size_bytes: 6.3e9,
            added_at: "2026-10-09T12:00:00Z",
          },
        ]),
      ),
      http.delete("/api/movies/5/files/9", () =>
        HttpResponse.json({ blocklisted: false, blocklist_unresolved: false }),
      ),
    );
    const queryClient = clientHoldingHome();
    renderMovie(5, queryClient);

    await loaded("The Odyssey");
    const name = "The Odyssey (2026) WEBDL-1080p.mkv";
    await userEvent.click(await screen.findByRole("button", { name: `Delete ${name}` }));
    await userEvent.click(await screen.findByRole("button", { name: "Delete file" }));

    await waitFor(() =>
      expect(staleHomeReads(queryClient)).toEqual({ home: true, calendar: true }),
    );
  });

  it("gets another copy of its file, then reads that cider looks for one", async () => {
    stubDesktop();
    const held = makeMovie({
      id: 5,
      title: "Dune",
      monitored: false,
      best_quality_reached: true,
      state: "available",
      quality: "WebDl2160p",
      last_imported_at: "2026-10-09T12:00:00Z",
    });
    const path = "/library/movies/Dune (2021)/Dune (2021) WEBDL-2160p.mkv";
    let sent: unknown = null;
    serveMovie({ movie: held, acquisition: makeAcquisitionStatus(), history: [] });
    server.use(
      http.get("/api/movies/5/files", () =>
        HttpResponse.json([
          {
            id: 9,
            movie_id: 5,
            path,
            quality: "WebDl2160p",
            size_bytes: 18_400_000_000,
            added_at: "2026-10-09T12:00:00Z",
          },
        ]),
      ),
      http.delete("/api/movies/5/files/9", ({ request }) => {
        sent = Object.fromEntries(new URL(request.url).searchParams);
        const gone = new Date(NOW.getTime() - 1000).toISOString();
        serveMovie({
          movie: {
            ...held,
            monitored: true,
            best_quality_reached: false,
            state: "missing",
            quality: null,
            last_imported_at: null,
            last_outcome: null,
          },
          acquisition: makeAcquisitionStatus(),
          history: [
            { id: 2, movie_id: 5, event: "deleted", detail: null, created_at: gone },
            { id: 1, movie_id: 5, event: "imported", detail: path, created_at: gone },
          ],
        });
        return HttpResponse.json({ blocklisted: true, blocklist_unresolved: false });
      }),
    );
    renderMovie(5);

    await loaded("Dune");
    await userEvent.click(
      await screen.findByRole("button", { name: "Delete Dune (2021) WEBDL-2160p.mkv" }),
    );
    await userEvent.click(await screen.findByRole("checkbox", { name: "Get another copy" }));
    await userEvent.click(screen.getByRole("button", { name: "Get another copy" }));

    expect(await screen.findByText("Looking for another copy")).toBeInTheDocument();
    expect(sent).toEqual({ path, size_bytes: "18400000000", get_another_copy: "true" });
    expect(screen.getByText("File deleted, searching for another copy")).toBeInTheDocument();
  });

  it("shows a failed read of the acquisition status where the blocklist goes", async () => {
    stubDesktop();
    serveMovie({
      acquisition: () => apiError(500, "internal", "The status could not be read."),
    });
    renderMovie();

    await loaded();
    expect(await screen.findByText("The status could not be read.")).toBeInTheDocument();
  });
});

describe("MovieDetail in the shell", () => {
  it("makes no request on a timer, and re-reads when a movie frame says the library changed", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    let socket: { send: (data: string) => void } | null = null;
    const reads = serveMovie();
    renderMusicInShell(`/admin/movies/${WILDWOOD.movie.id}`, (client) => {
      socket = client;
    });

    await waitFor(() => expect(reads.history).toBe(1));
    await act(() => vi.advanceTimersByTimeAsync(15_000));
    expect({ movie: reads.movie, history: reads.history }).toEqual({ movie: 1, history: 1 });
    expect(reads.acquisition).toBe(1);

    await waitFor(() => expect(socket).not.toBeNull());
    act(() =>
      socket?.send(
        JSON.stringify({
          type: "library.update",
          payload: { media_type: "movies", action: "changed", id: WILDWOOD.movie.id },
        }),
      ),
    );
    await waitFor(() => expect(reads).toEqual({ movie: 2, acquisition: 2, history: 2 }));
    vi.useRealTimers();
  });
});

describe("MovieDetail Watch in Plex", () => {
  const PATH = `/api/movies/${WILDWOOD.movie.id}`;
  const held = (fields: Partial<MovieView> = {}) => ({
    movie: { ...WILDWOOD.movie, ...HELD, ...fields },
  });

  it.each([
    {
      layout: "desktop" as const,
      searches: true,
      row: ["Search now", "Watch in Plex", "Find releases", "More movie actions"],
    },
    {
      layout: "desktop" as const,
      searches: false,
      row: ["Watch in Plex", "Find releases", "More movie actions"],
    },
    {
      layout: "phone" as const,
      searches: true,
      row: ["Search now", "Watch in Plex", "More movie actions"],
    },
    {
      layout: "phone" as const,
      searches: false,
      row: ["Find releases", "Watch in Plex", "More movie actions"],
    },
  ])(
    "stands before Find releases from lg and beside the menu below it, $layout, searching: $searches",
    async (page) => {
      if (page.layout === "desktop") {
        stubDesktop();
      }
      serveMovie(held(page.searches ? {} : { next_search_at: null }));
      servePlexLink(PATH, PLEX_LISTING);
      renderMovie();

      const link = await screen.findByRole("link", { name: "Watch in Plex" });
      expect(link).toHaveAttribute("href", PLEX_LISTING.web_url);
      expect(link).toHaveAttribute("data-variant", "outline");
      expect(headerActions()).toEqual(page.row);
    },
  );

  it("comes when the first file lands and goes with the last one, with no reload", async () => {
    stubDesktop();
    const plex = servePlexLink(PATH, PLEX_LISTING);
    const page = held({ last_imported_at: null });
    serveMovie(page);
    server.use(http.get(PATH, () => HttpResponse.json(page.movie)));
    const queryClient = testQueryClient();
    renderMovie(WILDWOOD.movie.id, queryClient);
    await loaded();
    expect(plex.asked).toBe(0);

    page.movie = held().movie;
    await act(() => invalidateLibrary(queryClient, "movies"));
    expect(await screen.findByRole("link", { name: "Watch in Plex" })).toBeInTheDocument();

    page.movie = held({ last_imported_at: null }).movie;
    await act(() => invalidateLibrary(queryClient, "movies"));
    await waitFor(() =>
      expect(screen.queryByRole("link", { name: "Watch in Plex" })).not.toBeInTheDocument(),
    );
    expect(plex.asked).toBe(1);
  });
});
