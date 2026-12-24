import { describe, expect, it } from "vitest";
import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse, ws } from "msw";

import type { DownloadsView, QueueItemView, TitleDayView } from "@/lib/api";
import { App } from "@/App";
import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { stubDesktop } from "@/test/music";
import { apiError, makeIdentity, makeQueueItem, makeSetupStatus } from "@/test/fixtures";
import {
  makeDownloadsMockup,
  makeDownloadsQueueMockup,
  makeHistoryMockup,
} from "@/test/mockups/downloads";
import { makeHomeMockup } from "@/test/mockups/home";

const queueSocket = ws.link(/\/ws$/);

const NOW = new Date();

function answer(value: DownloadsView | (() => Response)): Response {
  return typeof value === "function" ? value() : HttpResponse.json(value);
}

interface Served {
  downloads?: DownloadsView | (() => Response);
  history?: TitleDayView[] | (() => Response);
  queue?: QueueItemView[];
}

function serveDownloads({
  downloads = makeDownloadsMockup(NOW),
  history = makeHistoryMockup(NOW),
  queue = makeDownloadsQueueMockup(),
}: Served = {}): (string | null)[] {
  const shown: (string | null)[] = [];
  server.use(
    http.get("/api/me", () => HttpResponse.json(makeIdentity({ username: "owner" }))),
    http.get("/api/admin/requests", () => HttpResponse.json([])),
    http.get("/api/home", () => HttpResponse.json(makeHomeMockup())),
    http.get("/api/setup/status", () =>
      HttpResponse.json(makeSetupStatus({ completed_at: 1_700_000_000 })),
    ),
    http.get("/api/calendar", () => HttpResponse.json([])),
    http.get("/api/downloads", () => answer(downloads)),
    http.get("/api/activity/days", ({ request }) => {
      shown.push(new URL(request.url).searchParams.get("show"));
      return typeof history === "function"
        ? history()
        : HttpResponse.json({ items: history, nextCursor: null });
    }),
    queueSocket.addEventListener("connection", ({ client }) => {
      client.send(JSON.stringify({ type: "queue.update", payload: queue }));
    }),
  );
  return shown;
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
    .find((item) => item.textContent.includes(text));
  if (row === undefined) {
    throw new Error(`expected a row naming "${text}"`);
  }
  return row;
}

describe("Downloads", () => {
  it("counts what is stuck beside the section's heading, with no Needs a hand section", async () => {
    serveDownloads();
    renderDownloads();

    expect(await screen.findByText("3 stuck")).toBeInTheDocument();
    const title = screen.getByRole("heading", { level: 1 });
    expect(title.closest("header")).toHaveTextContent(/^HomeDownloads$/);
    expect(await section("Downloading")).toHaveTextContent(/^Downloading53 stuck/);
    expect(await section("History")).toHaveTextContent("Last 30 days: 37 titles got nothing");
    expect(screen.queryByRole("region", { name: /^Needs a hand/ })).toBeNull();
    expect(screen.queryByText(/need a hand/)).toBeNull();
  });

  it("follows by itself what a frame says changed: History, its count and the stuck downloads", async () => {
    let ended = false;
    const [imported, ...earlier] = makeHistoryMockup(NOW);
    serveDownloads({
      downloads: () =>
        HttpResponse.json(
          ended ? { stuck: [], titles_got_nothing: 38 } : { ...makeDownloadsMockup(NOW) },
        ),
      history: () =>
        HttpResponse.json({ items: ended ? [imported, ...earlier] : earlier, nextCursor: null }),
      queue: [],
    });
    let send: (data: string) => void = () => undefined;
    server.use(
      queueSocket.addEventListener("connection", ({ client }) => {
        send = (data) => client.send(data);
      }),
    );
    renderDownloads();
    const history = await section("History");
    expect(await within(history).findAllByRole("listitem")).toHaveLength(earlier.length);
    expect(await section("Downloading")).toHaveTextContent(/^Downloading3/);

    ended = true;
    const change = { media_type: "music", action: "changed", id: 7 };
    act(() => send(JSON.stringify({ type: "library.update", payload: change })));

    await waitFor(() =>
      expect(within(history).getAllByRole("listitem")).toHaveLength(earlier.length + 1),
    );
    expect(history).toHaveTextContent("Last 30 days: 38 titles got nothing");
    expect(await section("Downloading")).toHaveTextContent(/^Downloading(?!3)/);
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

    expect(await screen.findByText("1 queued · 3 stuck")).toBeInTheDocument();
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

  it.each([
    [1, "Last 30 days: 1 title got nothing"],
    [0, null],
  ])("says at the history's end that %i titles got nothing", async (count, text) => {
    serveDownloads({
      downloads: { stuck: [], titles_got_nothing: count },
      queue: [makeQueueItem({ state: { kind: "downloading" } })],
    });
    renderDownloads();

    const downloading = await section("Downloading");
    await waitFor(() => expect(downloading).toHaveTextContent(/^Downloading1/));
    const history = await section("History");
    if (text === null) {
      expect(history).not.toHaveTextContent("Last 30 days");
    } else {
      expect(history).toHaveTextContent(text);
    }
  });

  it("narrows the history with the segment and keeps the choice in the URL", async () => {
    const user = userEvent.setup();
    const shown = serveDownloads();
    renderDownloads();

    await screen.findByRole("list", { name: "History" });
    await user.click(screen.getByRole("radio", { name: "Failed" }));

    await waitFor(() => expect(shown).toEqual([null, "failed"]));
    expect(screen.getByRole("radio", { name: "Failed" })).toHaveAttribute("aria-checked", "true");
  });

  it("says each section is empty when nothing is in it", async () => {
    serveDownloads({
      downloads: { stuck: [], titles_got_nothing: 0 },
      history: [],
      queue: [],
    });
    renderDownloads();

    expect(await screen.findByText("Nothing downloading")).toBeInTheDocument();
    expect(await section("Downloading")).toHaveTextContent(/^Downloading0Nothing downloading$/);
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
    expect(downloading).toHaveTextContent(/^DownloadingSun Ra/);
  });

  it("counts nothing apart while every download moves", async () => {
    serveDownloads({
      downloads: { stuck: [], titles_got_nothing: 0 },
      queue: makeDownloadsQueueMockup().slice(0, 2),
    });
    renderDownloads();

    await screen.findByRole("list", { name: "Downloads" });
    expect(await section("Downloading")).toHaveTextContent(/^Downloading2Sun Ra/);
  });
});
