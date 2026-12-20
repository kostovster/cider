import { describe, expect, it } from "vitest";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";

import { Toaster } from "sonner";

import { Index } from "@/routes/admin/settings/sections/Index";
import { apiError, makeIdentity } from "@/test/fixtures";
import { stubDesktop } from "@/test/music";
import { renderWithProviders } from "@/test/render";
import { server } from "@/test/server";
import { makeSettingsMockup, settingsHandlers, type SettingsMockup } from "@/test/settings";

function serve(mockup: SettingsMockup = makeSettingsMockup(new Date())) {
  server.use(
    http.get("/api/me", () => HttpResponse.json(makeIdentity({ username: "owner" }))),
    ...settingsHandlers(mockup),
  );
}

function renderIndex() {
  return renderWithProviders(
    <>
      <Index />
      <Toaster />
    </>,
    ["/admin/settings"],
  );
}

// A row's link is named by its title, then its line.
function named(name: string): RegExp {
  return new RegExp(`^${name}(\\s|$)`);
}

function titleOf(link: HTMLElement): string | null | undefined {
  return link.querySelector(".font-medium")?.textContent;
}

function row(name: string): HTMLElement {
  const link = screen.getByRole("link", { name: named(name) });
  const element = link.closest('[data-slot="settings-row"]');
  if (!(element instanceof HTMLElement)) throw new Error(`no row holds the ${name} link`);
  return element;
}

async function lineOf(name: string): Promise<string> {
  await screen.findByRole("link", { name: named(name) });
  return waitFor(() => {
    const text = row(name).querySelector(".text-small")?.textContent ?? "";
    expect(text).not.toBe("");
    return text;
  });
}

const DESKTOP_LINES = [
  ["Sources", "RuTracker benched · 3 healthy"],
  ["Downloading", "qBittorrent and slskd healthy · 193 blocked releases"],
  ["Library", "Hardlinks unavailable on 1 of 3 roots · 11.3 TB free"],
  ["Media servers", "Plex connected · TMDB and MusicBrainz"],
  ["Quality", "3 profiles · 3 album types"],
  ["Access", "5 users · 3 on auto-approve"],
  ["Network", "Local-network addresses allowed"],
] as const;

const PHONE_LINES = [
  ["Sources", "RuTracker benched · 3 healthy"],
  ["Downloading", "2 clients healthy · 193 blocked"],
  ["Library", "Hardlinks unavailable on 1 root"],
  ["Media servers", "Plex connected · TMDB and MusicBrainz"],
  ["Quality", "3 profiles"],
  ["Access", "5 users · 3 on auto-approve"],
  ["Network", "Local-network addresses allowed"],
] as const;

describe("Settings index from lg", () => {
  it("opens on the account card, linking to Settings › Account", async () => {
    stubDesktop();
    serve();
    renderIndex();

    const account = await screen.findByRole("link", { name: named("owner") });
    expect(account).toHaveAttribute("href", "/admin/settings/account");
    expect(row("owner")).toHaveTextContent("Admin · Account and sessions");
  });

  it.each(DESKTOP_LINES)("gives %s its health line", async (name, line) => {
    stubDesktop();
    serve();
    renderIndex();

    expect(await lineOf(name)).toBe(line);
    expect(screen.getByRole("link", { name: named(name) })).toHaveAttribute(
      "href",
      expect.stringMatching(/^\/admin\/settings\/[a-z]+$/),
    );
  });

  it("lists the seven sections in one card, then the version", async () => {
    stubDesktop();
    serve();
    renderIndex();

    expect(await screen.findByText("cider 0.48.2")).toBeInTheDocument();
    const names = DESKTOP_LINES.map(([name]) => name);
    const card = row("Sources").parentElement;
    if (!card) throw new Error("the rows sit in a card");
    expect(within(card).getAllByRole("link").map(titleOf)).toEqual(names);
  });

  it("colours what needs the operator: the benched source red, the copying roots in the missing tone", async () => {
    stubDesktop();
    serve();
    renderIndex();

    await lineOf("Sources");
    expect(within(row("Sources")).getByText("RuTracker benched")).toHaveClass("text-status-failed");
    await lineOf("Library");
    expect(within(row("Library")).getByText("Hardlinks unavailable on 1 of 3 roots")).toHaveClass(
      "text-status-missing",
    );
  });

  it("tests the benched source inline, and confirms with a toast once it answers", async () => {
    const user = userEvent.setup();
    stubDesktop();
    const mockup = makeSettingsMockup(new Date());
    serve(mockup);
    const tested: string[] = [];
    server.use(
      http.post("/api/indexers/:id/test", ({ params }) => {
        tested.push(String(params.id));
        return HttpResponse.json({ status: "healthy" });
      }),
    );
    renderIndex();

    await user.click(await screen.findByRole("button", { name: "Test RuTracker" }));

    expect(await screen.findByText("RuTracker answered and is back in searches")).toBeVisible();
    expect(tested).toEqual(["1"]);
  });

  it("says under the row why the test failed, with no toast", async () => {
    const user = userEvent.setup();
    stubDesktop();
    serve();
    server.use(
      http.post("/api/indexers/:id/test", () =>
        HttpResponse.json({ status: "unhealthy", detail: "indexer timed out" }),
      ),
    );
    renderIndex();

    await user.click(await screen.findByRole("button", { name: "Test RuTracker" }));

    expect(await within(row("Sources")).findByRole("alert")).toHaveTextContent(
      "RuTracker still fails: indexer timed out",
    );
  });

  it("offers no fix when no source is benched", async () => {
    stubDesktop();
    const mockup = makeSettingsMockup(new Date());
    serve({
      ...mockup,
      indexers: mockup.indexers.map((indexer) =>
        indexer.id === 1 ? { ...indexer, sit_out: null } : indexer,
      ),
    });
    renderIndex();

    expect(await lineOf("Sources")).toBe("3 healthy");
    expect(screen.queryByRole("button", { name: /^Test/ })).toBeNull();
  });

  it("names a parked source among the facts, with no red lead and no fix", async () => {
    stubDesktop();
    const mockup = makeSettingsMockup(new Date());
    serve({
      ...mockup,
      indexers: mockup.indexers.map((indexer) =>
        indexer.id === 1 && indexer.sit_out !== null
          ? { ...indexer, sit_out: { ...indexer.sit_out, cause: "challenged" } }
          : indexer,
      ),
    });
    renderIndex();

    expect(await lineOf("Sources")).toBe(
      "3 healthy · RuTracker parked: blocked by the site's bot protection",
    );
    expect(screen.queryByRole("button", { name: /^Test/ })).toBeNull();
  });

  it("counts the roots imports copy into among the listed root folders only", async () => {
    stubDesktop();
    const mockup = makeSettingsMockup(new Date());
    const { attention } = mockup.home;
    serve({
      ...mockup,
      home: {
        ...mockup.home,
        attention: {
          ...attention,
          // Home keeps a removed root folder until the next hardlink check.
          hardlinks_unavailable: [
            ...attention.hardlinks_unavailable,
            { root_folder_id: 9, path: "/data/removed", clients: ["qBittorrent"] },
          ],
        },
      },
    });
    renderIndex();

    expect(await lineOf("Library")).toBe("Hardlinks unavailable on 1 of 3 roots · 11.3 TB free");
  });

  it("shows a failed read in its own row, with Retry", async () => {
    const user = userEvent.setup();
    stubDesktop();
    serve();
    let fail = true;
    server.use(
      http.get("/api/users", () =>
        fail
          ? apiError(500, "internal", "db")
          : HttpResponse.json(makeSettingsMockup(new Date()).users),
      ),
    );
    renderIndex();

    expect(await within(row("Access")).findByText("Couldn't read this section")).toBeVisible();
    expect(await lineOf("Network")).toBe("Local-network addresses allowed");

    fail = false;
    await user.click(within(row("Access")).getByRole("button", { name: "Retry" }));

    expect(await lineOf("Access")).toBe("5 users · 3 on auto-approve");
  });
});

describe("Settings index below lg", () => {
  it.each(PHONE_LINES)("gives %s its shorter health line", async (name, line) => {
    serve();
    renderIndex();

    expect(await lineOf(name)).toBe(line);
  });

  it("groups the sources of the library apart from the rest, with no inline fix", async () => {
    serve();
    renderIndex();

    await lineOf("Sources");
    const groups = [row("Sources").parentElement, row("Quality").parentElement];
    expect(
      groups.map((group) => (group ? within(group).getAllByRole("link").map(titleOf) : [])),
    ).toEqual([
      ["Sources", "Downloading", "Library", "Media servers"],
      ["Quality", "Access", "Network"],
    ]);
    expect(screen.queryByRole("button", { name: "Test RuTracker" })).toBeNull();
  });
});
