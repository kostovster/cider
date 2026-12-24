import { describe, expect, it } from "vitest";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { Toaster } from "sonner";

import type { BlocklistEntryView } from "@/lib/api";
import { targetName } from "@/lib/blocklist";
import { formatUnixDayMonth } from "@/lib/format";
import { stubDesktop } from "@/test/music";
import { renderWithProviders } from "@/test/render";
import { server } from "@/test/server";
import { makeBlocklistMockup } from "@/test/settings";
import { Where } from "@/test/where";
import { Blocklist } from "@/routes/admin/settings/Blocklist";
import { apiError } from "@/test/fixtures";

const NOW = new Date();
const ROUTE = "/admin/settings/blocklist";

function serve(
  entries: BlocklistEntryView[],
  refuse: (releaseId: string) => boolean = () => false,
) {
  const backend = { rows: [...entries], deletes: [] as string[] };
  server.use(
    http.get("/api/blocklist", () => HttpResponse.json(backend.rows)),
    http.delete("/api/blocklist/:releaseId", ({ params }) => {
      const releaseId = String(params.releaseId);
      backend.deletes.push(releaseId);
      if (refuse(releaseId)) {
        return apiError(500, "internal", "database is locked");
      }
      backend.rows = backend.rows.filter((entry) => entry.release_id !== releaseId);
      return new HttpResponse(null, { status: 204 });
    }),
  );
  return backend;
}

function renderPage(entry = ROUTE) {
  return renderWithProviders(
    <>
      <Blocklist />
      <Where />
      <Toaster />
    </>,
    [entry],
  );
}

function list(): HTMLElement {
  return screen.getByRole("list", { name: "Blocked releases" });
}

function rows(): HTMLElement[] {
  return within(list()).getAllByRole("listitem");
}

function targets(): string[] {
  return rows().map((row) => row.querySelector(".font-medium")?.textContent ?? "");
}

async function confirmUnblockAll(user: ReturnType<typeof userEvent.setup>, count: number) {
  await user.click(await screen.findByRole("button", { name: `Unblock all ${count}` }));
  const dialog = await screen.findByRole("dialog", { name: `Unblock ${count} releases?` });
  expect(within(dialog).getByText("cider may grab them again.")).toBeVisible();
  await user.click(within(dialog).getByRole("button", { name: "Unblock" }));
}

describe("Blocklist", () => {
  it("lists the first 50 releases, most recently blocked first, with no group headings", async () => {
    stubDesktop();
    const entries = makeBlocklistMockup(NOW);
    serve(entries);
    renderPage();

    await screen.findByRole("list", { name: "Blocked releases" });
    expect(rows()).toHaveLength(50);
    expect(targets()).toEqual(entries.slice(0, 50).map(targetName));
    expect(screen.getAllByRole("heading").map((heading) => heading.textContent)).toEqual([
      "Blocklist",
    ]);
    expect(screen.queryByText(/expire on their own/)).toBeNull();
  });

  it("shows 50 more at a time, counting what is left, until every release shows", async () => {
    stubDesktop();
    const user = userEvent.setup();
    serve(makeBlocklistMockup(NOW));
    renderPage();

    await user.click(await screen.findByRole("button", { name: "Show 50 more · 143 left" }));
    expect(rows()).toHaveLength(100);
    await user.click(screen.getByRole("button", { name: "Show 50 more · 93 left" }));
    expect(rows()).toHaveLength(150);
    await user.click(screen.getByRole("button", { name: "Show 43 more" }));

    expect(rows()).toHaveLength(193);
    expect(screen.queryByRole("button", { name: /^Show \d+ more/ })).toBeNull();
  });

  it("keeps how many it shows in the URL, so Back opens the list at the same length", async () => {
    stubDesktop();
    const user = userEvent.setup();
    serve(makeBlocklistMockup(NOW));
    const first = renderPage();

    await user.click(await screen.findByRole("button", { name: "Show 50 more · 143 left" }));
    expect(screen.getByTestId("where")).toHaveTextContent("?shown=100 REPLACE");
    first.unmount();

    renderPage(`${ROUTE}?shown=100`);
    await screen.findByRole("list", { name: "Blocked releases" });
    expect(rows()).toHaveLength(100);
  });

  it.each(["none", "-50", "1.5"])("shows the first 50 when the URL asks for %s", async (asked) => {
    stubDesktop();
    serve(makeBlocklistMockup(NOW));
    renderPage(`${ROUTE}?shown=${asked}`);

    await screen.findByRole("list", { name: "Blocked releases" });
    expect(rows()).toHaveLength(50);
  });

  it("starts again at the first 50 for a new search", async () => {
    stubDesktop();
    serve(makeBlocklistMockup(NOW));
    renderPage(`${ROUTE}?shown=100`);

    await userEvent.type(await screen.findByRole("searchbox"), "e");

    expect(screen.getByTestId("where")).toHaveTextContent("?q=e REPLACE");
  });

  it("starts again at the first 50 when the lens changes, keeping it in the URL", async () => {
    stubDesktop();
    const user = userEvent.setup();
    serve(makeBlocklistMockup(NOW));
    renderPage();

    await user.click(await screen.findByRole("button", { name: "Show 50 more · 143 left" }));
    expect(rows()).toHaveLength(100);
    await user.click(
      within(screen.getByRole("radiogroup", { name: "Show" })).getByRole("radio", {
        name: /Expiring/,
      }),
    );

    expect(rows()).toHaveLength(50);
    expect(screen.getByRole("button", { name: "Show 50 more · 127 left" })).toBeInTheDocument();
    expect(screen.getByTestId("where")).toHaveTextContent("?lens=expiring REPLACE");
  });

  it("draws each row in four columns: target over release, reason over source, expiry, Unblock", async () => {
    stubDesktop();
    const entries = makeBlocklistMockup(NOW);
    serve(entries);
    renderPage();

    await screen.findByRole("list", { name: "Blocked releases" });
    const [row] = rows();
    const first = entries[0];
    expect(row).toHaveTextContent(
      "DJ Cam · Underground VibesUnderground VibesThe other person refused the filesSoulseekExpires in 13 daysUnblock",
    );
    if (row === undefined) {
      throw new Error("a row expected");
    }
    expect(within(row).getByRole("link", { name: "DJ Cam · Underground Vibes" })).toHaveAttribute(
      "href",
      `/admin/albums/${first?.target_id ?? 0}`,
    );
    expect(within(row).getByRole("button", { name: /^Unblock/ })).toHaveAttribute(
      "data-variant",
      "outline",
    );
  });

  it("links each target to its page, and a target of a kind it has no page for to none", async () => {
    stubDesktop();
    const [blocked] = makeBlocklistMockup(NOW);
    if (blocked === undefined) {
      throw new Error("a blocked release expected");
    }
    const targeted = (kind: string | null, title: string, id: number): BlocklistEntryView => ({
      ...blocked,
      release_id: `release-of-${title}`,
      target_kind: kind,
      target_id: id,
      target_title: title,
      target_artist: null,
    });
    serve([
      targeted("movie", "Dune", 12),
      targeted("series", "Severance", 7),
      targeted("album", "Homework", 41),
      targeted("episode", "Cold Harbor", 5),
      targeted(null, "Sinners", 6),
    ]);
    renderPage();

    await screen.findByRole("list", { name: "Blocked releases" });
    expect(targets()).toEqual(["Dune", "Severance", "Homework", "Cold Harbor", "Sinners"]);
    expect(
      within(list())
        .getAllByRole("link")
        .map((link) => link.getAttribute("href")),
    ).toEqual(["/admin/movies/12", "/admin/series/7", "/admin/albums/41"]);
  });

  it("says a release that stays stays, with the day it was blocked", async () => {
    stubDesktop();
    const entries = makeBlocklistMockup(NOW);
    serve(entries);
    renderPage(`${ROUTE}?lens=staying`);

    await screen.findByRole("list", { name: "Blocked releases" });
    const [kept] = entries.filter((entry) => entry.kind !== "temporary");
    const [row] = rows();
    expect(row).toHaveTextContent(
      `Stays · blocked ${formatUnixDayMonth(kept?.blocklisted_at ?? 0)}`,
    );
    expect(row).not.toHaveTextContent("Expires");
  });

  it("counts every lens and keeps the chosen one and the search in the URL without a history entry", async () => {
    stubDesktop();
    const user = userEvent.setup();
    serve(makeBlocklistMockup(NOW));
    renderPage();

    const show = await screen.findByRole("radiogroup", { name: "Show" });
    await waitFor(() =>
      expect(
        within(show)
          .getAllByRole("radio")
          .map((chip) => chip.textContent),
      ).toEqual(["All 193", "Expiring 177", "Staying 16"]),
    );
    await user.click(within(show).getByRole("radio", { name: /Staying/ }));

    expect(screen.getByTestId("where")).toHaveTextContent("?lens=staying REPLACE");
    expect(rows()).toHaveLength(16);

    await user.type(
      screen.getByRole("searchbox", { name: "Search titles and releases" }),
      "creator",
    );
    expect(targets()).toEqual(["The Creator"]);
    expect(screen.getByTestId("where")).toHaveTextContent("q=creator");
  });

  it("finds an album by its artist, which leads its row", async () => {
    stubDesktop();
    const user = userEvent.setup();
    const [first, second] = makeBlocklistMockup(NOW);
    if (first === undefined || second === undefined) {
      throw new Error("two entries expected");
    }
    serve([{ ...first, target_title: "MORE", target_artist: "K/DA" }, second]);
    renderPage();

    await user.type(
      await screen.findByRole("searchbox", { name: "Search titles and releases" }),
      "k/da",
    );
    await waitFor(() => expect(targets()).toEqual(["K/DA · MORE"]));
  });

  it("Unblock all counts only the rows the search and lens leave", async () => {
    stubDesktop();
    const user = userEvent.setup();
    const entries = makeBlocklistMockup(NOW);
    const staying = entries.filter((entry) => entry.kind !== "temporary");
    const backend = serve(entries);
    renderPage(`${ROUTE}?lens=staying`);

    await confirmUnblockAll(user, 16);

    expect(await screen.findByText("Unblocked 16 releases")).toBeVisible();
    expect([...backend.deletes].sort()).toEqual(staying.map((entry) => entry.release_id).sort());
  });

  it("unblocks one release, confirming with a toast", async () => {
    stubDesktop();
    const user = userEvent.setup();
    const backend = serve(makeBlocklistMockup(NOW));
    renderPage();

    await user.click(await screen.findByRole("button", { name: "Unblock Underground Vibes" }));

    expect(await screen.findByText("Unblocked Underground Vibes")).toBeVisible();
    expect(backend.deletes).toEqual(["release-1"]);
    await waitFor(() =>
      expect(screen.queryByRole("button", { name: "Unblock Underground Vibes" })).toBeNull(),
    );
  });

  it("keeps a refused unblock under its row, no toast", async () => {
    stubDesktop();
    const user = userEvent.setup();
    serve(makeBlocklistMockup(NOW), () => true);
    renderPage();

    await user.click(await screen.findByRole("button", { name: "Unblock Underground Vibes" }));

    const row = screen.getByRole("button", { name: "Unblock Underground Vibes" }).closest("li");
    if (row === null) {
      throw new Error("the row expected");
    }
    expect(await within(row).findByRole("alert")).toHaveTextContent("database is locked");
    expect(document.querySelector("[data-sonner-toast]")).toBeNull();
  });

  it("Unblock all asks first and unblocks every matched release, the ones not shown yet included, keeping a partial failure above the list", async () => {
    stubDesktop();
    const user = userEvent.setup();
    const entries = makeBlocklistMockup(NOW);
    const refused = new Set(entries.slice(0, 2).map((entry) => entry.release_id));
    const backend = serve(entries, (releaseId) => refused.has(releaseId));
    renderPage();

    await screen.findByRole("list", { name: "Blocked releases" });
    expect(rows()).toHaveLength(50);
    await confirmUnblockAll(user, 193);

    expect(await screen.findByText("Unblocked 191 releases")).toBeVisible();
    expect([...backend.deletes].sort()).toEqual(entries.map((entry) => entry.release_id).sort());
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("database is locked");
    await waitFor(() => expect(rows()).toHaveLength(2));
    expect(
      alert.compareDocumentPosition(list()) & Node.DOCUMENT_POSITION_FOLLOWING,
      "the failure sits above the list",
    ).toBeTruthy();
  });

  it("holds every row a running Unblock all covers and sends each release once", async () => {
    stubDesktop();
    const user = userEvent.setup();
    const entries = makeBlocklistMockup(NOW);
    const staying = entries.filter((entry) => entry.kind !== "temporary");
    const deletes: string[] = [];
    let release: () => void = () => {};
    const held = new Promise<void>((resolve) => {
      release = resolve;
    });
    server.use(
      http.get("/api/blocklist", () => HttpResponse.json(entries)),
      http.delete("/api/blocklist/:releaseId", async ({ params }) => {
        deletes.push(String(params.releaseId));
        await held;
        return new HttpResponse(null, { status: 204 });
      }),
    );
    renderPage(`${ROUTE}?lens=staying`);

    await screen.findByRole("list", { name: "Blocked releases" });
    const [first, second] = rows();
    if (first === undefined || second === undefined) {
      throw new Error("two rows expected");
    }
    await user.click(within(first).getByRole("button"));
    await confirmUnblockAll(user, 16);

    const covered = within(second).getByRole("button");
    await waitFor(() => expect(covered).toBeDisabled());
    expect(covered).toHaveTextContent("Unblocking…");
    expect(screen.queryByRole("button", { name: /^Unblock all/ })).toBeNull();
    release();
    expect(await screen.findByText("Unblocked 15 releases")).toBeVisible();
    expect([...deletes].sort()).toEqual(staying.map((entry) => entry.release_id).sort());
  });

  it("sends nothing when Unblock all is cancelled", async () => {
    stubDesktop();
    const user = userEvent.setup();
    const backend = serve(makeBlocklistMockup(NOW));
    renderPage();

    await user.click(await screen.findByRole("button", { name: "Unblock all 193" }));
    await user.click(await screen.findByRole("button", { name: "Cancel" }));

    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(backend.deletes).toEqual([]);
  });

  it("draws the phone's rows: the release under the title, then the reason and when it expires or was blocked", async () => {
    const entries = makeBlocklistMockup(NOW);
    serve(entries);
    renderPage();

    await screen.findByRole("list", { name: "Blocked releases" });
    const [row] = rows();
    expect(row).toHaveTextContent(
      /^DJ Cam · Underground VibesUnderground VibesThe other person refused the files · Expires in 13 days/,
    );
    if (row === undefined) {
      throw new Error("a row expected");
    }
    expect(within(row).queryByRole("link"), "the phone row's one tap target is Unblock").toBeNull();
    const unblockAll = screen.getByRole("button", { name: "Unblock all 193" });
    expect(unblockAll).toHaveClass("h-11", "text-link");
    expect(
      unblockAll.compareDocumentPosition(list()) & Node.DOCUMENT_POSITION_FOLLOWING,
      "Unblock all sits above the list",
    ).toBeTruthy();
    expect(rows()).toHaveLength(50);
    expect(screen.getByRole("button", { name: "Show 50 more" })).toBeInTheDocument();
    expect(screen.getByRole("link", { name: "Downloading" })).toHaveAttribute(
      "href",
      "/admin/settings/downloading",
    );
  });

  it("reads a phone row that stays as the day it was blocked", async () => {
    serve(makeBlocklistMockup(NOW));
    renderPage(`${ROUTE}?q=creator`);

    await screen.findByRole("list", { name: "Blocked releases" });
    expect(rows()[0]).toHaveTextContent(
      /^The CreatorThe\.Creator\.2023\.1080p\.WEB-DL\.DDP5\.1\.H\.264-FLUXDeleted by you · Blocked /,
    );
  });

  it("says when nothing is blocked", async () => {
    stubDesktop();
    serve([]);
    renderPage();

    expect(await screen.findByText("Nothing blocked")).toBeVisible();
    expect(screen.getByText("Releases cider won't grab again show here.")).toBeVisible();
  });

  it("says when nothing matches the search", async () => {
    stubDesktop();
    serve(makeBlocklistMockup(NOW));
    renderPage(`${ROUTE}?q=nothing-like-this`);

    expect(await screen.findByText("No blocked release matches.")).toBeVisible();
  });

  it("shows a failed read with Retry", async () => {
    server.use(http.get("/api/blocklist", () => apiError(500, "internal", "db")));
    renderPage();

    expect(await screen.findByText("Couldn't load the blocklist")).toBeVisible();
  });
});
