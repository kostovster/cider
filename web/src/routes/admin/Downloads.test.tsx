import { describe, expect, it } from "vitest";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse, ws } from "msw";

import type { ActivityEntryView, DownloadsView, QueueItemView } from "@/lib/api";
import { App } from "@/App";
import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { stubDesktop } from "@/test/music";
import {
  apiError,
  makeDownloadsMockup,
  makeDownloadsQueueMockup,
  makeHistoryMockup,
  makeHomeMockup,
  makeIdentity,
  makeQueueItem,
  makeSetupStatus,
} from "@/test/fixtures";

const queueSocket = ws.link(/\/ws$/);

const NOW = new Date();

function answer(value: DownloadsView | (() => Response)): Response {
  return typeof value === "function" ? value() : HttpResponse.json(value);
}

interface Served {
  downloads?: DownloadsView | (() => Response);
  history?: ActivityEntryView[] | (() => Response);
  queue?: QueueItemView[];
}

function serveDownloads({
  downloads = makeDownloadsMockup(NOW),
  history = makeHistoryMockup(NOW),
  queue = makeDownloadsQueueMockup(),
}: Served = {}): string[] {
  const kinds: string[] = [];
  server.use(
    http.get("/api/me", () => HttpResponse.json(makeIdentity({ username: "owner" }))),
    http.get("/api/admin/requests", () => HttpResponse.json([])),
    http.get("/api/home", () => HttpResponse.json(makeHomeMockup())),
    http.get("/api/setup/status", () =>
      HttpResponse.json(makeSetupStatus({ completed_at: 1_700_000_000 })),
    ),
    http.get("/api/calendar", () => HttpResponse.json([])),
    http.get("/api/downloads", () => answer(downloads)),
    http.get("/api/activity", ({ request }) => {
      const kind = new URL(request.url).searchParams.get("kind") ?? "";
      kinds.push(kind);
      if (typeof history === "function") {
        return history();
      }
      const wanted = kind.split(",");
      return HttpResponse.json({
        items: history.filter((entry) => wanted.includes(entry.kind)),
        nextCursor: null,
      });
    }),
    queueSocket.addEventListener("connection", ({ client }) => {
      client.send(JSON.stringify({ type: "queue.update", payload: queue }));
    }),
  );
  return kinds;
}

function renderDownloads(path = "/admin/downloads") {
  return renderWithProviders(<App />, [path]);
}

function section(name: string): Promise<HTMLElement> {
  return screen.findByRole("region", { name: new RegExp(`^${name}`) });
}

function rowOf(list: HTMLElement, text: string): HTMLElement {
  const row = within(list)
    .getAllByRole("listitem")
    .find((item) => item.textContent?.includes(text));
  if (row === undefined) {
    throw new Error(`expected a row naming "${text}"`);
  }
  return row;
}

describe("Downloads", () => {
  it("counts what downloads and what is stuck under the title, with no Needs a hand section", async () => {
    serveDownloads();
    renderDownloads();

    expect(await screen.findByText("2 downloading · 3 stuck")).toBeInTheDocument();
    expect(screen.getByRole("heading", { level: 1 })).toHaveTextContent("Downloads");
    expect(await section("Downloading")).toHaveTextContent(/^Downloading5/);
    expect(await section("History")).toHaveTextContent("Last 30 days: 87 imported · 81 failed");
    expect(screen.queryByRole("region", { name: /^Needs a hand/ })).toBeNull();
    expect(screen.queryByText(/need a hand/)).toBeNull();
  });

  it("links back to Home with no search button and keeps Home the selected item", async () => {
    serveDownloads();
    renderDownloads();

    await screen.findByRole("heading", { level: 1, name: "Downloads" });
    const main = screen.getByRole("main");
    expect(within(main).getByRole("link", { name: "Home" })).toHaveAttribute("href", "/admin");
    expect(within(main).queryByRole("button", { name: "Open search" })).toBeNull();
    const tabs = screen.getByRole("navigation", { name: "Tabs" });
    expect(within(tabs).getByRole("link", { name: /^Home/ })).toHaveAttribute(
      "aria-current",
      "page",
    );
  });

  it("lists the downloads in flight with their progress, then the stuck grabs by their library name", async () => {
    serveDownloads();
    renderDownloads();

    const list = await screen.findByRole("list", { name: "Downloads" });
    const rows = within(list).getAllByRole("listitem");
    expect(rows.map((row) => row.querySelector("p")?.textContent)).toEqual([
      "Sun Ra · Lanquidity",
      "Johnny Clarke · None Shall Escape",
      "Jeff Mills and Rafael Leafar · The Override Switch",
      "Roni Size and Reprazent · In the Møde",
      "Matthew Dear · Asa Breed",
    ]);
    expect(rowOf(list, "Lanquidity")).toHaveTextContent(
      "slskd · 284 of 471 MB · 1.2 MB/s · 3 min left",
    );
    expect(within(rowOf(list, "Lanquidity")).getByRole("progressbar")).toHaveAttribute(
      "aria-valuenow",
      "60",
    );
    expect(rowOf(list, "In the Møde")).toHaveTextContent("slskd · No progress in 5 days");
  });

  it("counts the waiting downloads apart and lists the moving ones first", async () => {
    serveDownloads({
      queue: [
        makeQueueItem({ id: "w", title: "Clayface", movie_id: 5, state: { kind: "queued" } }),
        ...makeDownloadsQueueMockup(),
      ],
    });
    renderDownloads();

    expect(await screen.findByText("2 downloading · 1 queued · 3 stuck")).toBeInTheDocument();
    const list = await screen.findByRole("list", { name: "Downloads" });
    const [first, , third] = within(list).getAllByRole("listitem");
    expect(first).toHaveTextContent(/^Sun Ra · Lanquidity/);
    expect(third).toHaveTextContent(/^Clayface/);
  });

  it("removes a stuck grab from its download client once confirmed", async () => {
    stubDesktop();
    const user = userEvent.setup();
    serveDownloads();
    const removed: string[] = [];
    server.use(
      http.delete("/api/queue/:id", ({ params, request }) => {
        removed.push(`${String(params.id)}?${new URL(request.url).searchParams.toString()}`);
        return new HttpResponse(null, { status: 204 });
      }),
    );
    renderDownloads();

    const list = await screen.findByRole("list", { name: "Downloads" });
    await user.click(within(rowOf(list, "Asa Breed")).getByRole("button", { name: "Remove" }));
    const dialog = await screen.findByRole("dialog", { name: "Remove Matthew Dear · Asa Breed?" });
    await user.click(within(dialog).getByRole("button", { name: "Remove" }));

    await waitFor(() => expect(removed).toEqual(["q-703?delete_files=true"]));
    expect(await screen.findByText("Removed Matthew Dear · Asa Breed")).toBeInTheDocument();
  });

  it("removes a stuck grab with its phone icon button", async () => {
    const user = userEvent.setup();
    serveDownloads();
    const removed: string[] = [];
    server.use(
      http.delete("/api/queue/:id", ({ params }) => {
        removed.push(String(params.id));
        return new HttpResponse(null, { status: 204 });
      }),
    );
    renderDownloads();

    await user.click(
      await screen.findByRole("button", { name: "Remove Roni Size and Reprazent · In the Møde" }),
    );
    const dialog = await screen.findByRole("dialog");
    await user.click(within(dialog).getByRole("button", { name: "Remove" }));

    await waitFor(() => expect(removed).toEqual(["q-702"]));
  });

  it("keeps a refused remove in its dialog", async () => {
    stubDesktop();
    const user = userEvent.setup();
    serveDownloads();
    server.use(
      http.delete("/api/queue/:id", () => apiError(500, "internal", "slskd did not answer")),
    );
    renderDownloads();

    const list = await screen.findByRole("list", { name: "Downloads" });
    await user.click(within(rowOf(list, "Asa Breed")).getByRole("button", { name: "Remove" }));
    const dialog = await screen.findByRole("dialog");
    await user.click(within(dialog).getByRole("button", { name: "Remove" }));

    expect(await within(dialog).findByText("slskd did not answer")).toBeInTheDocument();
  });

  it("lists imports and failures, each with its outcome word, linked title and reason", async () => {
    const kinds = serveDownloads();
    renderDownloads();

    const history = await screen.findByRole("list", { name: "History" });
    expect(kinds).toEqual(["imported,upgraded,failed"]);
    expect(within(history).getAllByRole("listitem")).toHaveLength(8);
    const failed = rowOf(history, "Space Is the Place");
    expect(failed).toHaveTextContent(
      "Failed · Sun Ra · Space Is the PlaceA file in the Soulseek batch failed to transfer",
    );
    expect(
      within(failed).getByRole("link", { name: "Sun Ra · Space Is the Place" }),
    ).toHaveAttribute("href", "/admin/albums/32");
    expect(rowOf(history, "VisionQuest S1E7")).toHaveTextContent(
      "Imported · VisionQuest S1E7Today",
    );
  });

  it("names a single episode by its code and title, or by its code alone when it has none", async () => {
    serveDownloads();
    renderDownloads();

    const history = await screen.findByRole("list", { name: "History" });
    const episode = rowOf(history, "Tulsa King");
    expect(
      within(episode).getByRole("link", { name: "Tulsa King S4E4 · Square One" }),
    ).toHaveAttribute("href", "/admin/series/38?episode=381");
    expect(
      within(rowOf(history, "VisionQuest")).getByRole("link", { name: "VisionQuest S1E7" }),
    ).toBeInTheDocument();
  });

  it("narrows the history with the segment and keeps the choice in the URL", async () => {
    const user = userEvent.setup();
    const kinds = serveDownloads();
    renderDownloads();

    await screen.findByRole("list", { name: "History" });
    await user.click(screen.getByRole("radio", { name: "Failed" }));

    await waitFor(() =>
      expect(
        within(screen.getByRole("list", { name: "History" })).getAllByRole("listitem"),
      ).toHaveLength(3),
    );
    expect(kinds).toEqual(["imported,upgraded,failed", "failed"]);
    expect(screen.getByRole("radio", { name: "Failed" })).toHaveAttribute("aria-checked", "true");
  });

  it("says each section is empty when nothing is in it", async () => {
    serveDownloads({
      downloads: { stuck: [], last_30_days: { imported: 0, failed: 0 } },
      history: [],
      queue: [],
    });
    renderDownloads();

    await waitFor(() => expect(screen.getAllByText("Nothing downloading")).toHaveLength(2));
    expect(await section("Downloading")).toHaveTextContent("Nothing downloading");
    expect(
      await within(await section("History")).findByText("Nothing imported or failed yet"),
    ).toBeInTheDocument();
  });

  it("shows a failed read inside its own section, with Retry, and the rest of the page", async () => {
    const user = userEvent.setup();
    let fail = true;
    serveDownloads({
      history: () =>
        fail
          ? apiError(500, "internal", "The timeline could not be read.")
          : HttpResponse.json({ items: makeHistoryMockup(NOW), nextCursor: null }),
    });
    renderDownloads();

    const history = await section("History");
    expect(await within(history).findByRole("alert")).toHaveTextContent(
      "The timeline could not be read.",
    );
    expect(await screen.findByRole("list", { name: "Downloads" })).toBeInTheDocument();

    fail = false;
    await user.click(within(history).getByRole("button", { name: "Retry" }));
    expect(await screen.findByRole("list", { name: "History" })).toBeInTheDocument();
  });

  it("shows the stuck grabs' failed read beside the downloads in flight", async () => {
    serveDownloads({ downloads: () => apiError(500, "internal", "The grabs could not be read.") });
    renderDownloads();

    const downloading = await section("Downloading");
    expect(await within(downloading).findByRole("alert")).toHaveTextContent(
      "The grabs could not be read.",
    );
  });
});
