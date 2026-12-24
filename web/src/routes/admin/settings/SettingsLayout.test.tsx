import { useEffect, useState } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Route, Routes, useLocation } from "react-router";
import { http, HttpResponse } from "msw";

import { renderWithProviders } from "@/test/render";
import { server } from "@/test/server";
import { stubDesktop } from "@/test/music";
import { makeHomeView } from "@/test/fixtures";
import { makeHomeMockup } from "@/test/mockups/home";
import { useDirtyRegistration } from "@/components/primitives/unsaved-changes";
import { PageHeader } from "@/components/primitives/page-header";
import { PhoneSearchContext } from "@/components/primitives/phone-search-context";
import { SettingsLayout } from "@/routes/admin/settings/SettingsLayout";
import { PhoneHeaderAction } from "@/routes/admin/settings/phone-header-action";
import { classesOf, expectMark, surfaceOf } from "@/test/contrast";
import { useUiStore } from "@/store";

function DirtyJellyfin() {
  const [edited, setEdited] = useState(false);
  useDirtyRegistration("plex.jellyfin-server", "Jellyfin", edited);
  return (
    <label>
      <input type="checkbox" checked={edited} onChange={(e) => setEdited(e.target.checked)} />
      Edit Jellyfin
    </label>
  );
}

function LocationProbe() {
  const { pathname, hash } = useLocation();
  return <output aria-label="Location">{`${pathname}${hash}`}</output>;
}

function settingsTree() {
  return (
    <Routes>
      <Route path="/admin/settings" element={<SettingsLayout />}>
        <Route index element={<div>index body</div>} />
        <Route path="account" element={<div>account body</div>} />
        <Route
          path="sources"
          element={<section id="indexers" tabIndex={-1} aria-label="Indexers" />}
        />
        <Route path="downloading" element={<div>downloading body</div>} />
        <Route path="library" element={<LocationProbe />} />
        <Route
          path="plex"
          element={
            <>
              <DirtyJellyfin />
              <LocationProbe />
            </>
          }
        />
        <Route path="quality" element={<div>quality body</div>} />
        <Route
          path="blocklist"
          element={<PageHeader title="Blocklist" back={{ label: "Downloading", to: "/x" }} />}
        />
      </Route>
    </Routes>
  );
}

function serveHome(home = makeHomeView()) {
  server.use(http.get("/api/home", () => HttpResponse.json(home)));
}

function sectionNav(): HTMLElement {
  return screen.getByRole("navigation", { name: "Settings sections" });
}

function currentMarks(): Array<[string | null, string | null]> {
  return within(sectionNav())
    .getAllByRole("link")
    .filter((link) => link.hasAttribute("aria-current"))
    .map((link) => [link.textContent, link.getAttribute("aria-current")]);
}

afterEach(() => {
  useUiStore.getState().setCommandPaletteOpen(false);
});

describe("SettingsLayout from lg", () => {
  it("titles the page Settings once and links Account, then the seven sections", () => {
    stubDesktop();
    serveHome();
    renderWithProviders(settingsTree(), ["/admin/settings"]);

    expect(screen.getAllByRole("heading", { level: 1 }).map((h) => h.textContent)).toEqual([
      "Settings",
    ]);
    const links = within(sectionNav()).getAllByRole("link");
    expect(links.map((link) => [link.textContent, link.getAttribute("href")])).toEqual([
      ["Account", "/admin/settings/account"],
      ["Sources", "/admin/settings/sources"],
      ["Downloading", "/admin/settings/downloading"],
      ["Library", "/admin/settings/library"],
      ["Media servers", "/admin/settings/plex"],
      ["Quality", "/admin/settings/quality"],
      ["Access", "/admin/settings/access"],
      ["Network", "/admin/settings/network"],
    ]);
    expect(currentMarks()).toEqual([]);
    expect(screen.getByText("index body")).toBeInTheDocument();
  });

  it("opens a section's page with the section's name", () => {
    stubDesktop();
    serveHome();
    renderWithProviders(settingsTree(), ["/admin/settings/downloading"]);

    expect(screen.getByRole("heading", { level: 2, name: "Downloading" })).toBeInTheDocument();
    expect(screen.getByText("downloading body")).toBeInTheDocument();
  });

  it.each([
    ["/admin/settings/plex", "Media servers"],
    ["/admin/Settings/Plex", "Media servers"],
    ["/admin/%73ettings/plex", "Media servers"],
    ["/admin/settings/pl%65x", "Media servers"],
    ["/admin/settings/account", "Account"],
  ])("marks the section page %s as the current page", (path, label) => {
    stubDesktop();
    serveHome();
    renderWithProviders(settingsTree(), [path]);

    expect(currentMarks()).toEqual([[label, "page"]]);
  });

  it("marks Downloading as the current section, not the current page, on the blocklist", () => {
    stubDesktop();
    serveHome();
    renderWithProviders(settingsTree(), ["/admin/settings/blocklist"]);

    expect(currentMarks()).toEqual([["Downloading", "true"]]);
    expect(screen.queryByRole("heading", { level: 2, name: "Downloading" })).toBeNull();
  });

  it("dots Sources and Downloading red for what fails and Library in the missing tone for copying imports", async () => {
    stubDesktop();
    serveHome(
      makeHomeView({
        ...makeHomeMockup(),
        settings_health: { failing_sources: 1, failing_clients: 1 },
      }),
    );
    renderWithProviders(settingsTree(), ["/admin/settings"]);

    const nav = sectionNav();
    expect(await within(nav).findByRole("link", { name: "Sources (failing)" })).toBeInTheDocument();
    expect(within(nav).getByRole("link", { name: "Downloading (failing)" })).toBeInTheDocument();
    expect(
      within(nav).getByRole("link", { name: "Library (needs attention)" }),
    ).toBeInTheDocument();
    const dotted = within(nav)
      .getAllByRole("link")
      .filter((link) => /\((failing|needs attention)\)/.test(link.textContent))
      .map((link) => link.getAttribute("href"));
    expect(dotted).toEqual([
      "/admin/settings/sources",
      "/admin/settings/downloading",
      "/admin/settings/library",
    ]);
  });

  it("draws each nav link's focus ring inside the link", () => {
    stubDesktop();
    serveHome();
    renderWithProviders(settingsTree(), ["/admin/settings"]);

    for (const link of within(sectionNav()).getAllByRole("link")) {
      expect(link).toHaveClass("outline-none", "focus-visible:ring-2", "focus-visible:ring-inset");
    }
  });

  it("dots the nav item of a section holding unsaved changes", async () => {
    const user = userEvent.setup();
    stubDesktop();
    serveHome();
    renderWithProviders(settingsTree(), ["/admin/settings/plex"]);

    const plex = within(sectionNav()).getByRole("link", { name: /^Media servers/ });
    expect(plex).toHaveAccessibleName("Media servers");

    await user.click(screen.getByLabelText("Edit Jellyfin"));

    expect(plex).toHaveAccessibleName("Media servers (unsaved changes)");
    const dotted = within(sectionNav())
      .getAllByRole("link")
      .filter((link) => /unsaved changes/.test(link.textContent));
    expect(dotted).toEqual([plex]);
  });

  it("draws the dirty-section dot at 3:1 beside its nav item", async () => {
    const user = userEvent.setup();
    stubDesktop();
    serveHome();
    renderWithProviders(settingsTree(), ["/admin/settings/plex"]);
    await user.click(screen.getByLabelText("Edit Jellyfin"));
    const plex = within(sectionNav()).getByRole("link", { name: /unsaved changes/ });
    const dot = plex.querySelector("span[aria-hidden].bg-link");
    expectMark("dirty-section dot", classesOf(dot), surfaceOf(dot));
  });

  it("brings the group named by the hash into view", async () => {
    stubDesktop();
    serveHome();
    renderWithProviders(settingsTree(), ["/admin/settings/sources#indexers"]);

    const indexers = screen.getByRole("region", { name: "Indexers" });
    await waitFor(() => expect(indexers).toHaveFocus());
    expect(indexers).toHaveAttribute("data-highlighted");
  });
});

describe("SettingsLayout below lg", () => {
  it("pushes the index from Home: a back link to Home, then Settings", () => {
    serveHome();
    renderWithProviders(settingsTree(), ["/admin/settings"]);

    expect(screen.getByRole("link", { name: "Home" })).toHaveAttribute("href", "/admin");
    expect(screen.getByRole("heading", { level: 1, name: "Settings" })).toBeInTheDocument();
    expect(screen.queryByRole("navigation", { name: "Settings sections" })).toBeNull();
  });

  it("pushes a section from the index: a back link to Settings, then the section's name", () => {
    serveHome();
    renderWithProviders(settingsTree(), ["/admin/settings/account"]);

    expect(screen.getByRole("link", { name: "Settings" })).toHaveAttribute(
      "href",
      "/admin/settings",
    );
    expect(screen.getAllByRole("heading", { level: 1 }).map((h) => h.textContent)).toEqual([
      "Account",
    ]);
    expect(screen.getByText("account body")).toBeInTheDocument();
  });

  it("leaves a page below a section to draw its own header", () => {
    serveHome();
    renderWithProviders(settingsTree(), ["/admin/settings/blocklist"]);

    expect(screen.getAllByRole("heading", { level: 1 }).map((h) => h.textContent)).toEqual([
      "Blocklist",
    ]);
    expect(screen.getByRole("link", { name: "Downloading" })).toBeInTheDocument();
  });

  it("puts a section's header action beside its title", () => {
    serveHome();
    renderWithProviders(
      <Routes>
        <Route path="/admin/settings" element={<SettingsLayout />}>
          <Route
            path="sources"
            element={
              <PhoneHeaderAction>
                <button type="button">Add indexer</button>
              </PhoneHeaderAction>
            }
          />
        </Route>
      </Routes>,
      ["/admin/settings/sources"],
    );

    expect(screen.getByRole("button", { name: "Add indexer" }).closest("header")).toBe(
      screen.getByRole("heading", { level: 1, name: "Sources" }).closest("header"),
    );
  });

  it.each([
    ["the index", "/admin/settings", "Settings"],
    ["a section", "/admin/settings/quality", "Quality"],
    ["a sub-page", "/admin/settings/blocklist", "Blocklist"],
  ])("draws no global search on %s, where the shell offers it", async (_, path, title) => {
    serveHome();
    server.use(http.get("/api/quality-profiles", () => HttpResponse.json([])));
    renderWithProviders(
      <PhoneSearchContext.Provider value={vi.fn()}>{settingsTree()}</PhoneSearchContext.Provider>,
      [path],
    );

    expect(await screen.findByRole("heading", { level: 1, name: title })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Open search" })).toBeNull();
  });

  it("leaves / alone instead of opening the palette", async () => {
    const user = userEvent.setup();
    serveHome();
    renderWithProviders(settingsTree(), ["/admin/settings/downloading"]);

    await user.keyboard("/");

    expect(useUiStore.getState().commandPaletteOpen).toBe(false);
  });

  it("carries the Quality page's add menu in its title row", () => {
    serveHome();
    server.use(http.get("/api/quality-profiles", () => HttpResponse.json([])));
    renderWithProviders(settingsTree(), ["/admin/settings/quality"]);

    expect(screen.getByRole("button", { name: "Add profile" })).toBeInTheDocument();
  });
});

function resizableWindow(width: number): (next: number) => void {
  let current = width;
  const listeners = new Set<() => void>();
  vi.stubGlobal("matchMedia", (query: string) => {
    const min = Number(/\(min-width: (\d+)px\)/.exec(query)?.[1] ?? Number.NaN);
    return {
      get matches() {
        return min <= current;
      },
      media: query,
      onchange: null,
      addEventListener: (_type: string, listener: () => void) => listeners.add(listener),
      removeEventListener: (_type: string, listener: () => void) => listeners.delete(listener),
      addListener: () => undefined,
      removeListener: () => undefined,
      dispatchEvent: () => false,
    };
  });
  return (next) => {
    current = next;
    act(() => {
      for (const listener of listeners) {
        listener();
      }
    });
  };
}

function Draft({ onMount }: { onMount: () => void }) {
  const [text, setText] = useState("");
  useEffect(onMount, [onMount]);
  return (
    <label>
      Draft
      <input value={text} onChange={(event) => setText(event.target.value)} />
    </label>
  );
}

describe("SettingsLayout across the lg width", () => {
  it("keeps the open section mounted, its typed state kept, when the width crosses 1024 px", async () => {
    const user = userEvent.setup();
    const resize = resizableWindow(1280);
    let mounts = 0;
    const countMount = () => {
      mounts += 1;
    };
    serveHome();
    renderWithProviders(
      <Routes>
        <Route path="/admin/settings" element={<SettingsLayout />}>
          <Route path="downloading" element={<Draft onMount={countMount} />} />
        </Route>
      </Routes>,
      ["/admin/settings/downloading"],
    );
    await user.type(screen.getByRole("textbox", { name: "Draft" }), "unsaved");

    resize(390);
    expect(screen.getByRole("heading", { level: 1, name: "Downloading" })).toBeInTheDocument();
    resize(1280);

    expect(screen.getByRole("navigation", { name: "Settings sections" })).toBeInTheDocument();
    expect(screen.getByRole("textbox", { name: "Draft" })).toHaveValue("unsaved");
    expect(mounts).toBe(1);
  });
});

describe("SettingsLayout, a moved group", () => {
  it("opens a link to Sources' metadata group on Media servers, where it moved", async () => {
    serveHome();
    renderWithProviders(settingsTree(), ["/admin/settings/sources#metadata"]);

    expect(await screen.findByRole("status", { name: "Location" })).toHaveTextContent(
      "/admin/settings/plex#metadata",
    );
  });

  it("opens a link to Media servers' cleanup group on Library, where it moved", async () => {
    serveHome();
    renderWithProviders(settingsTree(), ["/admin/settings/plex#cleanup"]);

    expect(await screen.findByRole("status", { name: "Location" })).toHaveTextContent(
      "/admin/settings/library#cleanup",
    );
  });

  it("leaves Sources' own groups where they are", () => {
    serveHome();
    renderWithProviders(settingsTree(), ["/admin/settings/sources#indexers"]);

    expect(screen.getByRole("region", { name: "Indexers" })).toBeInTheDocument();
  });
});
