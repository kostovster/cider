import { afterEach, describe, expect, it, vi } from "vitest";
import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { delay, http, HttpResponse, ws } from "msw";
import { useLocation } from "react-router";
import { Toaster } from "sonner";

import type {
  ReviewDecisionRequest,
  ReviewDecisionView,
  ReviewItemView,
  ReviewPage,
  ScanStatusView,
} from "@/lib/api";
import { App } from "@/App";
import { createAppQueryClient } from "@/lib/queryClient";
import { queryKeys } from "@/lib/queryKeys";
import { SCAN_REVIEW_PATH } from "@/lib/pages";
import { server } from "@/test/server";
import { renderWithProviders, testQueryClient } from "@/test/render";
import { stubDesktop } from "@/test/music";
import {
  apiError,
  makeIdentity,
  makeReviewCandidate,
  makeReviewItem,
  makeReviewPage,
  makeScanIdle,
  makeSetupStatus,
} from "@/test/fixtures";
import { makeHomeMockup } from "@/test/mockups/home";
import { makeScanReviewMockup, makeScanRunningMockup } from "@/test/mockups/scan-review";
import { ScanReview } from "@/routes/admin/library/ScanReview";

const MOCKUP = makeScanReviewMockup(Date.now());

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

interface Served {
  page?: ReviewPage;
  scan?: ScanStatusView;
  decide?: (body: ReviewDecisionRequest) => Response | Promise<Response>;
  // What the list serves for a row once a decision on it was refused.
  refusedRow?: (row: ReviewItemView) => ReviewItemView;
}

function serveReview({
  page = MOCKUP.page,
  scan = makeScanIdle(),
  decide,
  refusedRow,
}: Served = {}) {
  const bodies: ReviewDecisionRequest[] = [];
  const resolved = new Set<number>();
  const refused = new Set<number>();
  server.use(
    http.get("/api/library/scan", () => HttpResponse.json(scan)),
    http.get("/api/library/scan/review", () => {
      const items = page.items
        .filter((row) => !resolved.has(row.id))
        .map((row) => (refused.has(row.id) && refusedRow ? refusedRow(row) : row));
      return HttpResponse.json({ ...page, items, total: page.total - resolved.size });
    }),
    http.get("/api/library/scan/review/:id/files", ({ params }) =>
      HttpResponse.json(MOCKUP.files.get(Number(params.id)) ?? { files: [], more: 0 }),
    ),
    http.post("/api/library/scan/review", async ({ request }) => {
      const body = (await request.json()) as ReviewDecisionRequest;
      bodies.push(body);
      const answer = decide
        ? await decide(body)
        : HttpResponse.json<ReviewDecisionView>(
            body.action === "skip" ? { state: "skipped" } : { state: "adopted" },
          );
      if (answer.status === 200) resolved.add(body.item_id);
      else refused.add(body.item_id);
      return answer;
    }),
  );
  return bodies;
}

function renderReview(search = "") {
  return renderWithProviders(
    <>
      <ScanReview />
      <Toaster />
    </>,
    [`${SCAN_REVIEW_PATH}${search}`],
  );
}

function Address() {
  return <p>url {useLocation().search}</p>;
}

function selectedTitle(): Promise<HTMLElement> {
  return screen.findByRole("heading", { level: 2 });
}

// Selection moves through the URL, so the heading changes a render later.
async function expectSelected(title: string): Promise<void> {
  await waitFor(() => expect(screen.getByRole("heading", { level: 2 })).toHaveTextContent(title));
}

describe("Scan review on desktop", () => {
  it("counts the folders to review and lists them oldest first beside the first one's evidence", async () => {
    stubDesktop();
    serveReview();
    renderReview();

    expect(await screen.findByText("5 folders to review")).toBeInTheDocument();
    expect(screen.getByRole("heading", { level: 1 })).toHaveTextContent("Scan review");
    expect(screen.getByRole("link", { name: "Home" })).toHaveAttribute("href", "/admin");
    const queue = screen.getByRole("navigation", { name: "Review queue" });
    expect(within(queue).getAllByRole("link")).toHaveLength(5);
    await expectSelected("Mushroom Jazz (1996)");
    expect(await screen.findByRole("list", { name: "Files" })).toBeInTheDocument();
  });

  it("shows the refusal the row kept, as after a reload, with its time and each file's cause", async () => {
    stubDesktop();
    serveReview();
    renderReview();

    const panel = await screen.findByRole("region", { name: "Adopt refused" });
    expect(panel).toHaveTextContent(/Today 09:14/);
    expect(panel).toHaveTextContent(
      "No file fits Mushroom Jazz: 11 titles disagree with their track, 1 file has no track at " +
        "its number.",
    );
    const files = await screen.findByRole("list", { name: "Files" });
    expect(
      within(files).getAllByText("The title disagrees with the track at this disc and number"),
    ).toHaveLength(11);
  });

  it("keeps Adopt off on the refused candidate and says why, until another is picked", async () => {
    stubDesktop();
    const bodies = serveReview();
    const user = userEvent.setup();
    renderReview();

    const adopt = await screen.findByRole("button", { name: /^Adopt/ });
    expect(adopt).toBeDisabled();
    expect(screen.getByText("Refused for this candidate")).toBeInTheDocument();
    await user.keyboard("a");
    expect(bodies).toEqual([]);

    await user.click(screen.getByRole("radio", { name: /Mushroom Jazz 2/ }));
    expect(adopt).toBeEnabled();
    expect(screen.queryByText("Refused for this candidate")).toBeNull();
    await user.click(adopt);
    await waitFor(() =>
      expect(bodies).toEqual([{ item_id: 101, action: "adopt", candidate_id: "mbid:farina:mj2" }]),
    );
  });

  it("opens a folder from the queue and keeps it in the URL", async () => {
    stubDesktop();
    serveReview();
    const user = userEvent.setup();
    renderReview();

    await user.click(await screen.findByRole("link", { name: /Liquid Spirit/ }));
    await expectSelected("Liquid Spirit");
    expect(screen.getByRole("link", { current: true })).toHaveTextContent("Liquid Spirit");
    expect(await screen.findByText("Tags: Liquid Spirit · disc 1, track 18 · 3:28")).toBeVisible();
  });

  it("opens the folder the URL names", async () => {
    stubDesktop();
    serveReview();
    renderReview("?item=221");

    await expectSelected("Older");
  });

  it("moves to the next folder with J and back with K, and the buttons stop at the ends", async () => {
    stubDesktop();
    serveReview();
    const user = userEvent.setup();
    renderReview("?item=214");

    await expectSelected("Liquid Spirit");
    await user.keyboard("j");
    await expectSelected("Crème 2 la crème (Summertape)");
    await user.keyboard("kk");
    await expectSelected("Home");
    await user.keyboard("k");
    await expectSelected("Mushroom Jazz (1996)");
    expect(screen.getByRole("button", { name: /^Previous/ })).toBeDisabled();
    await user.click(screen.getByRole("button", { name: /^Next/ }));
    await expectSelected("Home");
  });

  it("skips with S, confirms it, and moves on to the next folder", async () => {
    stubDesktop();
    const bodies = serveReview();
    const user = userEvent.setup();
    renderReview("?item=214");

    await expectSelected("Liquid Spirit");
    await user.keyboard("s");
    await waitFor(() => expect(bodies).toEqual([{ item_id: 214, action: "skip" }]));
    expect(await screen.findByText("Skipped Liquid Spirit")).toBeInTheDocument();
    await expectSelected("Crème 2 la crème (Summertape)");
    await waitFor(() => expect(screen.getByText("4 folders to review")).toBeInTheDocument());
  });

  it("adopts the picked candidate with A and confirms what the album recorded", async () => {
    stubDesktop();
    const bodies = serveReview({
      decide: () =>
        HttpResponse.json<ReviewDecisionView>({
          state: "album_adopted",
          album_id: 31,
          artist: "Gregory Porter",
          title: "Liquid Spirit",
          recorded: 1,
          already_recorded: 0,
          removed: 0,
          unrecorded: [],
          monitored: false,
        }),
    });
    const user = userEvent.setup();
    renderReview("?item=214");

    await expectSelected("Liquid Spirit");
    await user.keyboard("a");
    await waitFor(() =>
      expect(bodies).toEqual([{ item_id: 214, action: "adopt", candidate_id: "mbid:214:rg" }]),
    );
    expect(await screen.findByText("Adopted Gregory Porter – Liquid Spirit")).toBeInTheDocument();
    expect(screen.getByText("Recorded 1 file.")).toBeInTheDocument();
    expect(screen.getByText("The album is not monitored.")).toBeInTheDocument();
    await expectSelected("Crème 2 la crème (Summertape)");
  });

  it("hands the selection to the next folder when the queue drops the decided one before it answers", async () => {
    stubDesktop();
    const queryClient = testQueryClient();
    let decided = false;
    serveReview({
      decide: async () => {
        decided = true;
        await queryClient.refetchQueries({ queryKey: queryKeys.scanReview() });
        // Lets the screen render the queue without the row before the answer lands.
        await delay(50);
        return HttpResponse.json<ReviewDecisionView>({ state: "skipped" });
      },
    });
    server.use(
      http.get("/api/library/scan/review", () =>
        HttpResponse.json({
          ...MOCKUP.page,
          items: MOCKUP.page.items.filter((row) => !decided || row.id !== 214),
        }),
      ),
    );
    const user = userEvent.setup();
    renderWithProviders(
      <>
        <ScanReview />
        <Toaster />
      </>,
      [`${SCAN_REVIEW_PATH}?item=214`],
      { queryClient },
    );

    await expectSelected("Liquid Spirit");
    await user.keyboard("s");
    expect(await screen.findByText("Skipped Liquid Spirit")).toBeInTheDocument();
    await expectSelected("Crème 2 la crème (Summertape)");
  });

  it("moves back to the new last folder when the last one is decided, and keeps it in the URL", async () => {
    stubDesktop();
    serveReview();
    const user = userEvent.setup();
    renderWithProviders(
      <>
        <ScanReview />
        <Address />
      </>,
      [`${SCAN_REVIEW_PATH}?item=221`],
    );

    await expectSelected("Older");
    await user.keyboard("s");
    await expectSelected("Crème 2 la crème (Summertape)");
    expect(await screen.findByText("url ?item=215")).toBeInTheDocument();
  });

  it("counts the files an album already held and says it is monitored", async () => {
    stubDesktop();
    serveReview({
      decide: () =>
        HttpResponse.json<ReviewDecisionView>({
          state: "album_adopted",
          album_id: 31,
          artist: "Gregory Porter",
          title: "Liquid Spirit",
          recorded: 1,
          already_recorded: 2,
          removed: 0,
          unrecorded: [
            { file: "bonus.mp3", reason: "another album records it", cause: "on_another_album" },
          ],
          monitored: true,
        }),
    });
    const user = userEvent.setup();
    renderReview("?item=214");

    await expectSelected("Liquid Spirit");
    await user.keyboard("a");
    expect(
      await screen.findByText("Recorded 1 file; 2 files were already recorded."),
    ).toBeInTheDocument();
    expect(screen.getByText("Left out 1 file:")).toBeInTheDocument();
    expect(screen.getByText("The album is monitored.")).toBeInTheDocument();
  });

  it("confirms a movie Adopt by the picked candidate's title", async () => {
    stubDesktop();
    const movie = makeReviewItem({
      id: 42,
      path: "/movies/Teh Matriks (1999)",
      parsed_guess: { title: "Teh Matriks", year: 1999 },
      candidates: [
        makeReviewCandidate({ id: "tmdb:603", title: "The Matrix", poster_url: null }),
        makeReviewCandidate({ id: "tmdb:604", title: "The Matrix Reloaded", poster_url: null }),
      ],
    });
    const bodies = serveReview({ page: makeReviewPage({ items: [movie] }) });
    const user = userEvent.setup();
    renderReview();

    await user.click(await screen.findByRole("radio", { name: /The Matrix Reloaded/ }));
    await user.keyboard("a");
    expect(await screen.findByText("Adopted The Matrix Reloaded")).toBeInTheDocument();
    expect(bodies).toEqual([{ item_id: 42, action: "adopt", candidate_id: "tmdb:604" }]);
  });

  it("picks the top candidate again when a search replaces the row's candidates", async () => {
    stubDesktop();
    serveReview();
    const searched = [
      makeReviewCandidate({ id: "mbid:farina:mj-ltd", title: "Mushroom Jazz (limited)" }),
      makeReviewCandidate({ id: "mbid:farina:mj2", title: "Mushroom Jazz 2" }),
    ];
    server.use(
      http.post("/api/library/scan/review/101/search", () =>
        HttpResponse.json({ ...MOCKUP.page.items[0], candidates: searched }),
      ),
    );
    const user = userEvent.setup();
    renderReview();

    await user.click(await screen.findByRole("radio", { name: /Mushroom Jazz 2/ }));
    const candidates = screen.getByRole("region", { name: "Candidates" });
    await user.click(within(candidates).getByRole("button", { name: "Search another title" }));
    await user.click(screen.getByRole("button", { name: "Search" }));
    expect(await screen.findByRole("radio", { name: /Mushroom Jazz \(limited\)/ })).toBeChecked();
    expect(screen.getByRole("radio", { name: /Mushroom Jazz 2/ })).not.toBeChecked();
  });

  it("clears the refusal while the next decision runs", async () => {
    stubDesktop();
    serveReview({
      decide: async () => {
        await delay("infinite");
        return HttpResponse.json<ReviewDecisionView>({ state: "adopted" });
      },
    });
    const user = userEvent.setup();
    renderReview();

    expect(await screen.findByRole("region", { name: "Adopt refused" })).toBeInTheDocument();
    await user.click(screen.getByRole("radio", { name: /Mushroom Jazz 2/ }));
    await user.keyboard("a");
    await waitFor(() => expect(screen.queryByRole("region", { name: "Adopt refused" })).toBeNull());
    expect(screen.getByRole("button", { name: /^Adopt/ })).toBeDisabled();
  });

  it("leaves the letter keys alone while Shift is held", async () => {
    stubDesktop();
    const bodies = serveReview();
    const user = userEvent.setup();
    renderReview("?item=214");

    await expectSelected("Liquid Spirit");
    await user.keyboard("{Shift>}asj{/Shift}");
    expect(bodies).toEqual([]);
    await expectSelected("Liquid Spirit");
  });

  it("ignores the letter keys while a title is typed", async () => {
    stubDesktop();
    const bodies = serveReview();
    const user = userEvent.setup();
    renderReview("?item=214");

    await user.click(await screen.findByRole("button", { name: "Search another title" }));
    await user.keyboard("asjk");
    const field = screen.getByRole<HTMLInputElement>("textbox", { name: "Search another title" });
    expect(field.value).toContain("asjk");
    expect(bodies).toEqual([]);
    await expectSelected("Liquid Spirit");
  });

  it("opens Search another title from the refusal", async () => {
    stubDesktop();
    serveReview();
    const user = userEvent.setup();
    renderReview();

    const panel = await screen.findByRole("region", { name: "Adopt refused" });
    await user.click(within(panel).getByRole("button", { name: "Search another title" }));
    expect(screen.getByRole("textbox", { name: "Search another title" })).toHaveFocus();
  });

  function queueRow(folder: string): HTMLElement {
    const queue = screen.getByRole("navigation", { name: "Review queue" });
    return within(queue).getByRole("link", { name: new RegExp(folder) });
  }

  async function refuseThenSearchAgain(
    status: number,
    code: string,
    message: string,
    retryable: boolean,
  ): Promise<ReviewDecisionRequest[]> {
    const kept = {
      candidate_id: "mbid:214:rg",
      message,
      refused_at: Math.floor(Date.now() / 1000),
      files: [],
      retryable,
    };
    const bodies = serveReview({
      decide: () => apiError(status, code, message),
      refusedRow: (row) => ({ ...row, last_refusal: kept }),
    });
    const liquidSpirit = MOCKUP.page.items.find((row) => row.id === 214);
    server.use(
      http.post("/api/library/scan/review/214/search", () =>
        HttpResponse.json({ ...liquidSpirit, last_refusal: kept }),
      ),
    );
    const user = userEvent.setup();
    renderReview("?item=214");

    await selectedTitle();
    await user.keyboard("a");
    const panel = await screen.findByRole("region", { name: "Adopt refused" });
    await waitFor(() => expect(panel.querySelector("time")).not.toBeNull());
    const candidates = screen.getByRole("region", { name: "Candidates" });
    await user.click(within(candidates).getByRole("button", { name: "Search another title" }));
    await user.click(screen.getByRole("button", { name: "Search" }));
    await waitFor(() =>
      expect(screen.queryByRole("textbox", { name: "Search another title" })).toBeNull(),
    );
    const keptPanel = screen.getByRole("region", { name: "Adopt refused" });
    expect(keptPanel.querySelector("time")).not.toBeNull();
    expect(keptPanel).toHaveTextContent(new RegExp(message, "i"));
    return bodies;
  }

  it("leaves Adopt on for the candidate a provider failure refused, after Search another title", async () => {
    stubDesktop();
    const bodies = await refuseThenSearchAgain(502, "upstream", "an upstream service failed", true);

    const adopt = screen.getByRole("button", { name: /^Adopt/ });
    expect(adopt).toBeEnabled();
    expect(screen.queryByText("Refused for this candidate")).toBeNull();
    const candidates = screen.getByRole("region", { name: "Candidates" });
    expect(within(candidates).queryByText("Refused")).toBeNull();
    expect(within(queueRow("Liquid Spirit")).queryByText("Refused")).toBeNull();
    await userEvent.setup().click(adopt);
    await waitFor(() => expect(bodies).toHaveLength(2));
  });

  it("keeps Adopt off for the candidate a 4xx refused, after Search another title", async () => {
    stubDesktop();
    const bodies = await refuseThenSearchAgain(
      409,
      "conflict",
      "another series already holds this candidate",
      false,
    );

    expect(screen.getByRole("button", { name: /^Adopt/ })).toBeDisabled();
    expect(screen.getByText("Refused for this candidate")).toBeInTheDocument();
    const candidates = screen.getByRole("region", { name: "Candidates" });
    expect(within(candidates).getByText("Refused")).toBeInTheDocument();
    expect(within(queueRow("Liquid Spirit")).getByText("Refused")).toBeInTheDocument();
    expect(bodies).toHaveLength(1);
  });

  it("shows a refused Adopt on the folder, not as a toast, then the refusal the row kept", async () => {
    stubDesktop();
    const reason = "its tags name another album";
    serveReview({
      decide: async () => {
        await delay(20);
        return apiError(
          422,
          "unprocessable",
          `no file in the folder was recorded on the chosen album: ${reason} (1 file): "x.mp3"`,
        );
      },
      refusedRow: (row) => ({
        ...row,
        last_refusal: {
          candidate_id: "mbid:214:rg",
          message: "kept",
          refused_at: Math.floor(Date.now() / 1000),
          files: [{ file: "x.mp3", reason, cause: "tagged_for_another_album" }],
          retryable: false,
        },
      }),
    });
    const user = userEvent.setup();
    renderReview("?item=214");

    await selectedTitle();
    await user.keyboard("a");
    const panel = await screen.findByRole("region", { name: "Adopt refused" });
    await waitFor(() =>
      expect(panel).toHaveTextContent(
        "No file fits Liquid Spirit: 1 file is tagged for another album.",
      ),
    );
    expect(panel.querySelector("time")).not.toBeNull();
    expect(document.querySelector("[data-sonner-toast]")).toBeNull();
    expect(screen.getByRole("button", { name: /^Adopt/ })).toBeDisabled();
    expect(screen.getByText("Refused for this candidate")).toBeInTheDocument();
  });

  it("shows the server's message on the folder when a decision is refused before it is kept", async () => {
    stubDesktop();
    serveReview({
      decide: () => apiError(409, "already_resolved", "The review row is already resolved."),
    });
    const user = userEvent.setup();
    renderReview("?item=214");

    await selectedTitle();
    await user.keyboard("s");
    const panel = await screen.findByRole("region", { name: "Skip refused" });
    expect(panel).toHaveTextContent("The review row is already resolved.");
    expect(document.querySelector("[data-sonner-toast]")).toBeNull();
  });

  it("shows a decision the router's limit cut off as still running", async () => {
    stubDesktop();
    serveReview({
      decide: () => apiError(503, "timeout", "the request took too long; it may still finish"),
    });
    const user = userEvent.setup();
    renderReview("?item=214");

    await selectedTitle();
    await user.keyboard("a");
    const panel = await screen.findByRole("region", { name: "Still running" });
    expect(panel).toHaveTextContent("The request took too long; it may still finish");
  });

  it("shows the running scan above the queue, linking to Library scan", async () => {
    stubDesktop();
    serveReview({ scan: makeScanRunningMockup() });
    renderReview();

    const strip = await screen.findByRole("status");
    expect(strip).toHaveTextContent(
      "A scan is running · music 1,312 of 3,101 folders · new folders join this list as they are found",
    );
    expect(within(strip).getByRole("link", { name: "Library scan" })).toHaveAttribute(
      "href",
      "/admin/settings/library#library-scan",
    );
  });

  it("names each scanning root by its library's own word", async () => {
    stubDesktop();
    const running = makeScanRunningMockup();
    serveReview({
      scan: {
        ...running,
        roots: running.roots.map((root) =>
          root.media_type === "tv" ? { ...root, walk: { phase: "scanning" }, done: 4 } : root,
        ),
      },
    });
    renderReview();

    expect(await screen.findByRole("status")).toHaveTextContent(
      "A scan is running · series 4 of 50 folders, music 1,312 of 3,101 folders · new folders join this list as they are found",
    );
  });

  it.each([
    [{ done: 4210, total: 30_052 }, "Writing names into songs · 4,210 of 30,052"],
    [{ done: 0, total: 0 }, "Writing names into songs"],
  ])("says of a scan writing names into songs how far it has got at %j", async (naming, words) => {
    stubDesktop();
    serveReview({ scan: { ...makeScanRunningMockup(), naming } });
    renderReview();

    const strip = await screen.findByRole("status");
    expect(strip).toHaveTextContent(new RegExp(`^${words}Library scan$`));
    expect(within(strip).getByRole("link", { name: "Library scan" })).toBeInTheDocument();
  });

  it("shows no scan strip while no scan runs", async () => {
    stubDesktop();
    serveReview();
    renderReview();

    await selectedTitle();
    expect(screen.queryByRole("status")).toBeNull();
  });

  it("reads the queue again every 10 s while a scan runs", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    stubDesktop();
    const first = makeReviewItem({ id: 1 });
    const found = makeReviewItem({ id: 2, path: "/movies/Heat (1995)/Heat.mkv" });
    let page: ReviewPage = makeReviewPage({ items: [first] });
    server.use(
      http.get("/api/library/scan", () => HttpResponse.json(makeScanRunningMockup())),
      http.get("/api/library/scan/review", () => HttpResponse.json(page)),
      http.get("/api/library/scan/review/:id/files", () =>
        HttpResponse.json({ files: [], more: 0 }),
      ),
    );
    renderReview();

    expect(await screen.findByText("1 folder to review")).toBeInTheDocument();
    page = makeReviewPage({ items: [first, found] });
    await act(() => vi.advanceTimersByTimeAsync(10_000));
    expect(await screen.findByText("2 folders to review")).toBeInTheDocument();
  });

  it("lists the folders the scan's last tick sent to review once the scan stops running", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    stubDesktop();
    const first = makeReviewItem({ id: 1 });
    const last = makeReviewItem({ id: 2, path: "/movies/Heat (1995)/Heat.mkv" });
    let scan: ScanStatusView = makeScanRunningMockup();
    let page: ReviewPage = makeReviewPage({ items: [first] });
    server.use(
      http.get("/api/library/scan", () => HttpResponse.json(scan)),
      http.get("/api/library/scan/review", () => HttpResponse.json(page)),
      http.get("/api/library/scan/review/:id/files", () =>
        HttpResponse.json({ files: [], more: 0 }),
      ),
    );
    renderReview();

    expect(await screen.findByText("1 folder to review")).toBeInTheDocument();
    expect(screen.getByRole("status")).toHaveTextContent("A scan is running");
    page = makeReviewPage({ items: [first, last] });
    scan = makeScanIdle();
    await act(() => vi.advanceTimersByTimeAsync(1_500));
    await waitFor(() => expect(screen.queryByRole("status")).toBeNull());
    expect(await screen.findByText("2 folders to review")).toBeInTheDocument();
  });

  it("never sends a filesystem path in a decision", async () => {
    stubDesktop();
    const bodies = serveReview();
    const user = userEvent.setup();
    renderReview("?item=213");

    await selectedTitle();
    await user.keyboard("a");
    await waitFor(() => expect(bodies).toHaveLength(1));
    expect(JSON.stringify(bodies)).not.toContain("/music");
    expect(screen.queryByRole("textbox")).toBeNull();
  });
});

// A queue one row longer than the screen lists, each row named for its place.
const LONG_QUEUE = Array.from({ length: 201 }, (_, at) =>
  makeReviewItem({ id: at + 1, path: `/movies/Folder ${at + 1}.mkv` }),
);

function serveLongQueue() {
  const bodies = serveReview({
    page: makeReviewPage({ items: LONG_QUEUE.slice(0, 200), total: LONG_QUEUE.length, limit: 200 }),
  });
  server.use(
    http.get("/api/library/scan/review/:id", ({ params }) => {
      const id = Number(params.id);
      const row = LONG_QUEUE.find((candidate) => candidate.id === id);
      if (row === undefined) return apiError(404, "not_found", "not found");
      if (bodies.some((body) => body.item_id === id)) {
        return apiError(409, "conflict", `review item ${id} is already skipped`);
      }
      return HttpResponse.json(row);
    }),
  );
  return bodies;
}

describe("Scan review links", () => {
  it("opens a linked folder past the listed rows and decides that folder", async () => {
    stubDesktop();
    const bodies = serveLongQueue();
    const user = userEvent.setup();
    renderReview("?item=201");

    const shown = (await selectedTitle()).textContent;
    await user.keyboard("s");
    await waitFor(() => expect(bodies).toHaveLength(1));
    expect({ shown, decided: bodies }).toEqual({
      shown: "Folder 201.mkv",
      decided: [{ item_id: 201, action: "skip" }],
    });
    await expectSelected("Folder 1.mkv");
  });

  it("opens a linked folder past the listed rows on the phone", async () => {
    serveLongQueue();
    renderReview("?item=201");

    expect(
      await screen.findByRole("heading", { level: 1, name: "Folder 201.mkv" }),
    ).toBeInTheDocument();
    expect(screen.getByText("/movies/Folder 201.mkv")).toBeInTheDocument();
    expect(screen.getByText("Scan review")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Next" })).toBeDisabled();
  });

  it.each([
    ["a decided folder", "?item=201", "Already decided"],
    ["no folder", "?item=999", "No such folder"],
    ["no number", "?item=oldest", "No such folder"],
  ])("says a link names %s and offers nothing to decide", async (_case, search, notice) => {
    stubDesktop();
    const bodies = serveLongQueue();
    bodies.push({ item_id: 201, action: "skip" });
    const user = userEvent.setup();
    renderReview(search);

    expect(await screen.findByText(notice)).toBeInTheDocument();
    expect(screen.queryByRole("heading", { level: 2 })).toBeNull();
    expect(screen.queryByRole("button", { name: /^(Skip|Adopt)/ })).toBeNull();
    await user.keyboard("s");
    expect(bodies).toHaveLength(1);
    await user.click(screen.getByRole("link", { name: "Review the oldest folder" }));
    await expectSelected("Folder 1.mkv");
  });

  it("hands a decided linked folder over after one read, with the app's own retries", async () => {
    stubDesktop();
    serveLongQueue();
    let reads = 0;
    server.use(
      http.get("/api/library/scan/review/201", () => {
        reads += 1;
        return apiError(409, "conflict", "review item 201 is already skipped");
      }),
    );
    renderWithProviders(
      <>
        <ScanReview />
        <Toaster />
      </>,
      [`${SCAN_REVIEW_PATH}?item=201`],
      { queryClient: createAppQueryClient() },
    );

    expect(await screen.findByText("Already decided")).toBeInTheDocument();
    expect(reads).toBe(1);
  });

  it("shows the searched candidates of a linked folder past the listed rows", async () => {
    stubDesktop();
    const linked = makeReviewItem({
      id: 201,
      path: "/movies/Folder 201.mkv",
      candidates: [makeReviewCandidate({ id: "tmdb:201", title: "Old title 201" })],
    });
    const searched = {
      ...linked,
      candidates: [makeReviewCandidate({ id: "tmdb:9001", title: "New title" })],
    };
    let current = linked;
    serveLongQueue();
    server.use(
      http.get("/api/library/scan/review/:id", () => HttpResponse.json(current)),
      http.post("/api/library/scan/review/201/search", () => {
        current = searched;
        return HttpResponse.json(searched);
      }),
    );
    const user = userEvent.setup();
    renderReview("?item=201");

    expect(await screen.findByRole("radio", { name: /Old title 201/ })).toBeChecked();
    const candidates = screen.getByRole("region", { name: "Candidates" });
    await user.click(within(candidates).getByRole("button", { name: "Search another title" }));
    await user.click(screen.getByRole("button", { name: "Search" }));
    expect(await screen.findByRole("radio", { name: /New title/ })).toBeChecked();
  });

  it("shows a linked folder that failed to load with a Retry that reads it again", async () => {
    stubDesktop();
    serveLongQueue();
    let calls = 0;
    server.use(
      http.get("/api/library/scan/review/:id", () => {
        calls += 1;
        return calls === 1
          ? apiError(500, "internal", "The folder could not be read.")
          : HttpResponse.json(LONG_QUEUE[200]);
      }),
    );
    const user = userEvent.setup();
    renderReview("?item=201");

    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("The folder could not be read.");
    await user.click(within(alert).getByRole("button", { name: "Retry" }));
    await expectSelected("Folder 201.mkv");
  });
});

describe("Scan review page states", () => {
  it("shows a skeleton while the queue loads", async () => {
    serveReview();
    server.use(
      http.get("/api/library/scan/review", async () => {
        await delay("infinite");
        return HttpResponse.json(MOCKUP.page);
      }),
    );
    const { container } = renderReview();

    await waitFor(() => expect(container.querySelector('[data-slot="skeleton"]')).not.toBeNull());
  });

  it("shows a failed load with a Retry that reads again", async () => {
    let calls = 0;
    serveReview();
    server.use(
      http.get("/api/library/scan/review", () => {
        calls += 1;
        return calls === 1
          ? apiError(500, "internal", "The queue could not be read.")
          : HttpResponse.json(MOCKUP.page);
      }),
    );
    const user = userEvent.setup();
    renderReview();

    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("The queue could not be read.");
    await user.click(within(alert).getByRole("button", { name: "Retry" }));
    expect(await screen.findByText("1 of 5")).toBeInTheDocument();
  });

  it("says nothing needs review when the queue is empty", async () => {
    serveReview({ page: makeReviewPage({ items: [] }) });
    renderReview();

    expect(await screen.findByText("Nothing needs review")).toBeInTheDocument();
    expect(screen.getByRole("heading", { level: 1 })).toHaveTextContent("Scan review");
  });
});

describe("Scan review on the phone", () => {
  it("shows one folder at a time, counted, with previous and next", async () => {
    serveReview();
    const user = userEvent.setup();
    renderReview();

    expect(await screen.findByText("1 of 5")).toBeInTheDocument();
    expect(await screen.findByRole("heading", { level: 1 })).toHaveTextContent(
      "Mushroom Jazz (1996)",
    );
    expect(screen.queryByRole("navigation", { name: "Review queue" })).toBeNull();
    expect(screen.getByRole("button", { name: "Previous" })).toBeDisabled();
    await user.click(screen.getByRole("button", { name: "Next" }));
    expect(await screen.findByText("2 of 5")).toBeInTheDocument();
    expect(screen.getByRole("heading", { level: 1 })).toHaveTextContent("Home");
    expect(screen.getByRole("link", { name: "Close" })).toHaveAttribute("href", "/admin");
  });

  it("keeps Skip and Adopt in a sticky bar, with the refused candidate's reason above them", async () => {
    serveReview();
    renderReview();

    await screen.findByText("1 of 5");
    const bar = document.querySelector<HTMLElement>('[data-slot="action-bar"]');
    if (bar === null) throw new Error("no action bar");
    expect(bar).toHaveClass("sticky", "bottom-0");
    expect(bar).toHaveTextContent("Refused for this candidate");
    expect(within(bar).getByRole("button", { name: "Skip" })).toBeEnabled();
    expect(within(bar).getByRole("button", { name: "Adopt" })).toBeDisabled();
  });

  it("groups the refused files under each cause", async () => {
    serveReview();
    renderReview();

    const files = await screen.findByRole("list", { name: "Files" });
    expect(
      within(files).getByText("The title disagrees with the track at this disc and number")
        .parentElement,
    ).toHaveTextContent("11");
  });

  it("shows the running scan under the task bar", async () => {
    serveReview({ scan: makeScanRunningMockup() });
    renderReview();

    expect(await screen.findByRole("status")).toHaveTextContent(
      "Scan running: music 1,312 of 3,101 folders. New folders join this list as they are found.",
    );
  });

  it("says of a scan writing names into songs how far it has got", async () => {
    serveReview({
      scan: { ...makeScanRunningMockup(), naming: { done: 4210, total: 30_052 } },
    });
    renderReview();

    expect(await screen.findByRole("status")).toHaveTextContent(
      /^Writing names into songs · 4,210 of 30,052$/,
    );
  });

  it("hides the tab bar in the app shell", async () => {
    serveReview();
    server.use(
      http.get("/api/me", () => HttpResponse.json(makeIdentity({ username: "owner" }))),
      http.get("/api/admin/requests", () => HttpResponse.json([])),
      http.get("/api/home", () => HttpResponse.json(makeHomeMockup())),
      http.get("/api/setup/status", () =>
        HttpResponse.json(makeSetupStatus({ completed_at: 1_700_000_000 })),
      ),
      http.get("/api/calendar", () => HttpResponse.json([])),
      ws.link(/\/ws$/).addEventListener("connection", () => undefined),
    );
    const user = userEvent.setup();
    renderWithProviders(<App />, [SCAN_REVIEW_PATH]);

    expect(await screen.findByText("1 of 5")).toBeInTheDocument();
    expect(screen.queryByRole("navigation", { name: "Tabs" })).toBeNull();
    await user.click(screen.getByRole("link", { name: "Close" }));
    expect(await screen.findByRole("navigation", { name: "Tabs" })).toBeInTheDocument();
  });
});
