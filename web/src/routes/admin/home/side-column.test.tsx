import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";

import { apiError, makeHomeMockup, makeHomeView, makeQueueItem } from "@/test/fixtures";
import {
  homeToday,
  libraryPanel,
  needsYouRows,
  nextWeeks,
  renderHome,
  serveHome,
} from "@/test/home";
import { stubDesktop } from "@/test/music";
import { server } from "@/test/server";

beforeEach(() => {
  vi.useFakeTimers({ now: homeToday, toFake: ["Date"] });
});

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe("Home's Needs you", () => {
  it("lists only what the operator acts on, one row each, counted in its header", async () => {
    stubDesktop();
    serveHome();
    renderHome();

    const panel = await screen.findByRole("region", { name: "Needs you 4" });
    const rows = within(panel).getAllByRole("link");
    expect(rows.map((row) => [row.textContent, row.getAttribute("href")])).toEqual([
      ["MixtapeTorrentBenched · 12 timeouts in a rowOpen", "/admin/settings/sources#indexers"],
      ["5 folders need a matchMushroom Jazz and 4 moreReview", "/admin/library/review"],
      ["3 album grabs stuckNo progress since grabbed · slskdView", "/admin/downloads#downloading"],
      ["Hardlinks unavailableImports copy · 1 rootOpen", "/admin/settings/library#root-folders"],
    ]);
    expect(within(panel).queryByText(/wanted|missing tracks|imported/)).toBeNull();
  });

  it("lists a scan waiting on a setting first, with its bar", async () => {
    stubDesktop();
    serveHome({
      home: makeHomeView({
        attention: {
          ...makeHomeMockup().attention,
          scan_waiting: {
            waiting_for: ["tmdb_api_key"],
            roots: [
              {
                path: "/music",
                media_type: "music",
                walk: { phase: "scanning" },
                done: 1312,
                total: 3101,
              },
            ],
            sent_to_review: 19,
          },
        },
      }),
    });
    renderHome();

    const [scan] = await needsYouRows();
    expect(scan).toHaveTextContent("Library scan is waiting for a TMDB API key");
    expect(scan).toHaveAttribute("href", "/admin/settings/plex#metadata");
    expect(scan && within(scan).getByRole("progressbar")).toHaveAttribute("aria-valuenow", "42");
  });

  it("draws Review as a link word, with no filled primary on the page's side", async () => {
    stubDesktop();
    serveHome();
    renderHome();

    const panel = await screen.findByRole("region", { name: /^Needs you/ });
    expect(within(panel).getByText("Review")).toHaveClass("text-link");
    expect(panel.querySelector(".bg-primary")).toBeNull();
  });

  it("shows no panel when nothing needs the operator, and no Home badge", async () => {
    stubDesktop();
    serveHome({
      home: makeHomeView({
        attention: {
          ...makeHomeView().attention,
          movies_missing: { count: 12, in_cinemas: 5, waiting_for_release: 3 },
        },
      }),
    });
    renderHome();

    expect(await within(await libraryPanel()).findByText("12 movies wanted")).toBeInTheDocument();
    expect(screen.queryByRole("region", { name: /^Needs you/ })).toBeNull();
    expect(screen.queryByText("Nothing needs you")).toBeNull();
    const sidebar = screen.getByRole("navigation", { name: "Primary" });
    expect(within(sidebar).getByRole("link", { name: /^Home/ })).toHaveTextContent(/^Home$/);
  });

  it("shows a failed read in its place, with Retry, beside the list", async () => {
    stubDesktop();
    let fail = true;
    serveHome({
      home: () =>
        fail
          ? apiError(500, "internal", "Home could not be read.")
          : HttpResponse.json(makeHomeMockup()),
    });
    const user = userEvent.setup();
    renderHome();

    expect(await screen.findByText("Home could not be read.")).toBeInTheDocument();
    expect(await within(await nextWeeks()).findByText("Wildwood")).toBeInTheDocument();
    expect(within(await libraryPanel()).getByText("Nothing downloading")).toBeInTheDocument();

    fail = false;
    await user.click(screen.getByRole("button", { name: "Retry" }));
    expect(await needsYouRows()).toHaveLength(4);
  });

  it("names the failing source on the Settings item's red dot", async () => {
    stubDesktop();
    serveHome();
    renderHome();

    const sidebar = await screen.findByRole("navigation", { name: "Primary" });
    expect(
      await within(sidebar).findByRole("link", { name: "Settings: 1 source failing" }),
    ).toBeInTheDocument();
  });

  it("puts no dot on the Settings item while imports only copy, and keeps the row", async () => {
    stubDesktop();
    serveHome({
      home: makeHomeView({
        attention: {
          ...makeHomeView().attention,
          hardlinks_unavailable: [{ root_folder_id: 3, path: "/music", clients: ["qBittorrent"] }],
        },
      }),
    });
    renderHome();

    expect(await needsYouRows()).toHaveLength(1);
    const sidebar = screen.getByRole("navigation", { name: "Primary" });
    expect(within(sidebar).getByRole("link", { name: "Settings" })).toBeInTheDocument();
  });

  it("goes once an import changes a title and the re-read finds nothing to act on", async () => {
    stubDesktop();
    let reads = 0;
    const { send } = serveHome({
      home: () => {
        reads += 1;
        return HttpResponse.json(reads === 1 ? makeHomeMockup() : makeHomeView());
      },
    });
    renderHome();
    expect(await needsYouRows()).toHaveLength(4);

    await send({
      type: "library.update",
      payload: { media_type: "movies", action: "changed", id: 7 },
    });

    await waitFor(() => expect(screen.queryByRole("region", { name: /^Needs you/ })).toBeNull());
  });
});

describe("Home's Library panel", () => {
  it("counts what downloads now, then the library's four numbers, each a link", async () => {
    stubDesktop();
    serveHome({
      queue: [
        makeQueueItem({ id: "a", state: { kind: "downloading" } }),
        makeQueueItem({ id: "b", state: { kind: "downloading" } }),
        makeQueueItem({ id: "c", state: { kind: "queued" } }),
        makeQueueItem({ id: "d", state: { kind: "completed" } }),
      ],
    });
    renderHome();

    const panel = await libraryPanel();
    const downloading = await within(panel).findByRole("link", { name: /^2 downloading/ });
    expect(downloading).toHaveTextContent(/^2 downloading · 1 queued$/);
    expect(downloading).toHaveAttribute("href", "/admin/downloads#downloading");
    const stats = [
      [/Movies$/, "23 Movies", "/admin/movies"],
      [/Series$/, "43 Series", "/admin/series"],
      [/artists$/, "2,539 Albums · 409 artists", "/admin/artists"],
      [/Free space$/, "11.3 TB Free space", "/admin/settings/library#root-folders"],
    ] as const;
    for (const [name, text, href] of stats) {
      const link = await within(panel).findByRole("link", { name });
      expect([link.textContent, link.getAttribute("href")]).toEqual([text, href]);
    }
  });

  it("lists the backlog as plain links, from Home's read", async () => {
    stubDesktop();
    serveHome();
    renderHome();

    const panel = await libraryPanel();
    const lines = [
      [/^12 movies/, "12 movies wanted5 in cinemas · 3 not out yet", "/admin/movies?lens=missing"],
      [
        /^194 albums/,
        "194 albums missing trackscider keeps searching",
        "/admin/artists?lens=missing",
      ],
      [
        /^53 imported/,
        "53 imported · 74 failedLast 30 days",
        "/admin/downloads?history=failed#history",
      ],
    ] as const;
    for (const [name, text, href] of lines) {
      const link = await within(panel).findByRole("link", { name });
      expect([link.textContent, link.getAttribute("href")]).toEqual([text, href]);
      expect(link.querySelector("[class*='text-status']")).toBeNull();
    }
  });

  it("says nothing downloads while the queue is empty", async () => {
    stubDesktop();
    serveHome({ queue: [] });
    renderHome();

    expect(
      await within(await libraryPanel()).findByRole("link", { name: "Nothing downloading" }),
    ).toHaveAttribute("href", "/admin/downloads#downloading");
  });

  it("opens the failed history from the 30-day line", async () => {
    stubDesktop();
    serveHome();
    const kinds: string[] = [];
    server.use(
      http.get("/api/downloads", () =>
        HttpResponse.json({ stuck: [], last_30_days: { imported: 0, failed: 0 } }),
      ),
      http.get("/api/activity", ({ request }) => {
        kinds.push(new URL(request.url).searchParams.get("kind") ?? "");
        return HttpResponse.json({ items: [], nextCursor: null });
      }),
    );
    const user = userEvent.setup();
    renderHome();

    await user.click(
      await within(await libraryPanel()).findByRole("link", { name: /^53 imported/ }),
    );

    expect(await screen.findByRole("heading", { level: 1, name: "Downloads" })).toBeInTheDocument();
    expect(await screen.findByRole("radio", { name: "Failed" })).toHaveAttribute(
      "aria-checked",
      "true",
    );
    await waitFor(() => expect(kinds).toEqual(["failed"]));
  });
});

describe("Needs you on the phone", () => {
  it("names what needs the operator in one row, which opens the rows in a sheet", async () => {
    serveHome();
    const user = userEvent.setup();
    renderHome();

    const row = await screen.findByRole("button", { name: "4 need you" });
    expect(row).toHaveAccessibleDescription(
      "MixtapeTorrent benched · 5 folders · 3 stuck grabs · 1 root copying",
    );
    expect(screen.queryByRole("list", { name: "Needs you" })).toBeNull();

    await user.click(row);

    const sheet = await screen.findByRole("dialog", { name: "Needs you" });
    const links = within(sheet).getAllByRole("link");
    expect(links.map((link) => link.getAttribute("href"))).toEqual([
      "/admin/settings/sources#indexers",
      "/admin/library/review",
      "/admin/downloads#downloading",
      "/admin/settings/library#root-folders",
    ]);
    expect(links[1]).toHaveTextContent("5 folders need a matchMushroom Jazz and 4 moreReview");
    await user.click(within(sheet).getByRole("button", { name: "Done" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });

  it("names a silent download client first, and leads to it from the sheet", async () => {
    const home = makeHomeMockup();
    serveHome({
      home: {
        ...home,
        attention: {
          ...home.attention,
          clients_not_answering: [
            { client_id: 1, name: "qBittorrent", since: homeToday.getTime() / 1000 },
          ],
        },
      },
    });
    const user = userEvent.setup();
    renderHome();

    const row = await screen.findByRole("button", { name: "5 need you" });
    expect(row).toHaveAccessibleDescription(/^qBittorrent not answering · MixtapeTorrent benched/);
    await user.click(row);

    const sheet = await screen.findByRole("dialog", { name: "Needs you" });
    const [first] = within(sheet).getAllByRole("link");
    expect(first).toHaveTextContent(/^qBittorrentNot answering · since \d\d:\d\dOpen$/);
    expect(first).toHaveAttribute("href", "/admin/settings/downloading#download-clients");
  });

  it("shows no Needs you row when nothing needs the operator", async () => {
    serveHome({ home: makeHomeView() });
    renderHome();

    expect(
      await screen.findByText("30 in the next 4 weeks · 3 arrived this week"),
    ).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /needs? you$/ })).toBeNull();
  });
});
