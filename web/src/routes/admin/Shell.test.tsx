import { describe, expect, it, beforeEach, afterEach, vi } from "vitest";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { Link, Route, Routes } from "react-router";

import { server } from "@/test/server";
import { renderAdminShell, renderWithProviders } from "@/test/render";
import { makeAdminRequestView, makeHomeView, makeIdentity } from "@/test/fixtures";
import { useUiStore } from "@/store";
import { useDirtyRegistration } from "@/components/primitives/unsaved-changes";
import { PageHeader } from "@/components/primitives/page-header";
import { DetailHeader } from "@/components/blocks/detail-header";
import { Account } from "@/routes/admin/settings/sections/Account";
import { SettingsLayout } from "@/routes/admin/settings/SettingsLayout";
import { makeSessionsMockup } from "@/test/settings";
import { Location } from "@/test/where";
import { clearCsrfCookie, setCsrfCookie } from "@/test/csrf";
import { AdminShell } from "@/routes/admin/Shell";
import { RequireAdmin } from "@/routes/admin/RequireAdmin";
import { useTaskScreen } from "@/routes/admin/shell/task-screen";
import {
  AT_REST_AND_HOVERED,
  classesOf,
  expectCaption,
  expectText,
  FOCUS_VISIBLE,
  HOVER,
  NON_TEXT,
  REST,
  surfaceOf,
} from "@/test/contrast";
import { renderedEdgeStripes } from "@/test/edge-stripes";

const ME = "/api/me";

interface Sockets {
  instances: FakeSocket[];
}

class FakeSocket {
  static CONNECTING = 0;
  static OPEN = 1;
  static CLOSING = 2;
  static CLOSED = 3;
  onopen: (() => void) | null = null;
  onclose: (() => void) | null = null;
  onerror: (() => void) | null = null;
  onmessage: ((event: { data: unknown }) => void) | null = null;
  close = vi.fn();
  send = vi.fn();
  constructor(
    public url: string,
    public protocols: string[],
  ) {}
}

function installSocket(): Sockets {
  const sockets: Sockets = { instances: [] };
  class Tracked extends FakeSocket {
    constructor(url: string, protocols: string[]) {
      super(url, protocols);
      sockets.instances.push(this);
    }
  }
  vi.stubGlobal("WebSocket", Tracked);
  return sockets;
}

function stubMe(status: 200 | 401 | 500): void {
  server.use(
    http.get(ME, () => {
      if (status === 200) {
        return HttpResponse.json(makeIdentity());
      }
      return new HttpResponse(null, { status });
    }),
  );
}

function stubBootstrapNotNeeded(): void {
  server.use(http.get("/api/bootstrap/status", () => HttpResponse.json({ needed: false })));
}

function DirtySettings() {
  useDirtyRegistration("account.password", "Password", true);
  return <div>Settings page</div>;
}

function TaskPage() {
  useTaskScreen();
  return <Link to="/admin/movies">Leave the task</Link>;
}

function renderShellAt(initialEntries: string[]) {
  return renderWithProviders(
    <>
      <Location />
      <Routes>
        <Route
          path="/admin/*"
          element={
            <RequireAdmin>
              <AdminShell />
            </RequireAdmin>
          }
        >
          <Route index element={<div>Home page</div>} />
          <Route path="movies" element={<div>Movies page</div>} />
          <Route path="task" element={<TaskPage />} />
          <Route
            path="movies/:id"
            element={
              <DetailHeader
                art={{ shape: "poster", src: null, alt: "", fallback: "film" }}
                title="Blade Runner"
                meta="1982"
                state={{ sentence: "Available" }}
                actions={null}
                phoneActions={null}
                back={{ label: "Movies", to: "/admin/movies" }}
              />
            }
          />
          <Route path="requests" element={<PageHeader title="Requests" />} />
          <Route path="settings" element={<SettingsLayout />}>
            <Route path="account" element={<Account />} />
          </Route>
          <Route path="settings/*" element={<div>Settings page</div>} />
        </Route>
      </Routes>
    </>,
    initialEntries,
  );
}

// The Requests badges read the pending queue and the Settings dot Home's
// conditions; an empty queue and nothing failing show none.
beforeEach(() => {
  server.use(
    http.get("/api/admin/requests", () => HttpResponse.json([])),
    http.get("/api/home", () => HttpResponse.json(makeHomeView())),
  );
});

describe("AdminShell auth gate (via RequireAdmin)", () => {
  beforeEach(() => {
    localStorage.clear();
    installSocket();
  });
  afterEach(() => {
    vi.unstubAllGlobals();
    clearCsrfCookie();
  });

  it("renders a shell-shaped skeleton while identity is loading", async () => {
    let resolve: (() => void) | undefined;
    const pending = new Promise<void>((r) => {
      resolve = r;
    });
    server.use(
      http.get(ME, async () => {
        await pending;
        return HttpResponse.json(makeIdentity());
      }),
    );

    renderAdminShell();

    expect(await screen.findByTestId("shell-skeleton")).toBeInTheDocument();
    resolve?.();
  });

  it("mounts the sidebar with Home, the library, Requests and Settings for an operator", async () => {
    stubMe(200);

    renderAdminShell(["/admin"]);

    const nav = await screen.findByRole("navigation", { name: "Primary" });
    const links = within(nav).getAllByRole("link");
    expect(links.map((l) => l.textContent)).toEqual([
      "Home",
      "Movies",
      "Series",
      "Music",
      "Requests",
      "Settings",
    ]);
  });

  it("shows the signed-in user at the sidebar's foot with an Account and Log out menu", async () => {
    const user = userEvent.setup();
    stubMe(200);
    stubBootstrapNotNeeded();

    renderAdminShell(["/admin"]);

    const block = await screen.findByRole("button", { name: "Account menu" });
    expect(block).toHaveTextContent("operator");
    expect(block).toHaveTextContent("admin");

    await user.click(block);
    const items = await screen.findAllByRole("menuitem");
    expect(items.map((item) => item.textContent)).toEqual(["Account", "Log out"]);
  });

  it("opens Account from the user menu", async () => {
    const user = userEvent.setup();
    stubMe(200);
    stubBootstrapNotNeeded();
    server.use(
      http.get("/api/me/sessions", () => HttpResponse.json(makeSessionsMockup(new Date()))),
    );

    renderShellAt(["/admin/movies"]);

    await user.click(await screen.findByRole("button", { name: "Account menu" }));
    await user.click(await screen.findByRole("menuitem", { name: "Account" }));

    await waitFor(() =>
      expect(screen.getByTestId("location")).toHaveTextContent(/^\/admin\/settings\/account$/),
    );
  });

  it("selects Settings in the sidebar and Home in the tab bar on a settings page", async () => {
    stubMe(200);

    renderShellAt(["/admin/settings/sources"]);

    const sidebar = await screen.findByRole("navigation", { name: "Primary" });
    expect(within(sidebar).getByRole("link", { name: "Settings" })).toHaveAttribute(
      "aria-current",
      "page",
    );
    const tabs = screen.getByRole("navigation", { name: "Tabs" });
    expect(within(tabs).getByRole("link", { name: "Home" })).toHaveAttribute(
      "aria-current",
      "page",
    );
    expect(within(tabs).queryByRole("link", { name: "Settings" })).not.toBeInTheDocument();
  });

  it("offers no Upcoming item in the sidebar or the tab bar, Home being the list", async () => {
    stubMe(200);

    renderShellAt(["/admin"]);

    const sidebar = await screen.findByRole("navigation", { name: "Primary" });
    expect(within(sidebar).queryByRole("link", { name: "Upcoming" })).not.toBeInTheDocument();
    expect(within(sidebar).getByRole("link", { name: "Home" })).toHaveAttribute(
      "aria-current",
      "page",
    );
    const tabs = screen.getByRole("navigation", { name: "Tabs" });
    expect(within(tabs).queryByRole("link", { name: "Upcoming" })).not.toBeInTheDocument();
  });

  it("opens with a skip link that moves focus to the main content", async () => {
    const user = userEvent.setup();
    stubMe(200);

    renderAdminShell(["/admin"]);
    await screen.findByRole("navigation", { name: "Primary" });

    await user.tab();
    const skip = screen.getByRole("link", { name: "Skip to content" });
    expect(skip).toHaveFocus();

    await user.keyboard("{Enter}");
    const main = screen.getByRole("main");
    expect(main).toHaveAttribute("id", "main");
    expect(main).toHaveFocus();
    expect(window.location.hash).toBe("");
  });

  it("logs out from the account dropdown and returns to the login screen", async () => {
    const user = userEvent.setup();
    let loggedIn = true;
    server.use(
      http.get(ME, () =>
        loggedIn ? HttpResponse.json(makeIdentity()) : new HttpResponse(null, { status: 401 }),
      ),
    );
    stubBootstrapNotNeeded();
    let logoutCalled = false;
    server.use(
      http.post("/api/logout", () => {
        logoutCalled = true;
        loggedIn = false;
        return new HttpResponse(null, { status: 204 });
      }),
    );

    renderAdminShell(["/admin"]);

    await user.click(await screen.findByRole("button", { name: "Account menu" }));
    await user.click(await screen.findByRole("menuitem", { name: "Log out" }));

    await waitFor(() => expect(logoutCalled).toBe(true));
    // me refetches, now 401, so the shell drops to the login screen.
    expect(await screen.findByLabelText(/password/i)).toBeInTheDocument();
    expect(screen.queryByRole("navigation", { name: "Primary" })).not.toBeInTheDocument();
  });

  it("logs out over unsaved edits straight to the login at /admin, with no discard prompt", async () => {
    const user = userEvent.setup();
    let loggedIn = true;
    server.use(
      http.get(ME, () =>
        loggedIn ? HttpResponse.json(makeIdentity()) : new HttpResponse(null, { status: 401 }),
      ),
      http.post("/api/logout", () => {
        loggedIn = false;
        return new HttpResponse(null, { status: 204 });
      }),
    );
    stubBootstrapNotNeeded();

    renderWithProviders(
      <>
        <Location />
        <Routes>
          <Route
            path="/admin/*"
            element={
              <RequireAdmin>
                <AdminShell />
              </RequireAdmin>
            }
          >
            <Route index element={<div>Home page</div>} />
            <Route path="settings" element={<DirtySettings />} />
          </Route>
        </Routes>
      </>,
      ["/admin/settings"],
    );

    await user.click(await screen.findByRole("button", { name: "Account menu" }));
    await user.click(await screen.findByRole("menuitem", { name: "Log out" }));

    expect(await screen.findByLabelText(/password/i)).toBeInTheDocument();
    await waitFor(() => expect(screen.getByTestId("location")).toHaveTextContent(/^\/admin$/));
    expect(
      screen.queryByRole("dialog", { name: "Discard unsaved changes?" }),
    ).not.toBeInTheDocument();
  });

  it("logs out from Settings › Account's header below lg, where the sidebar is not rendered", async () => {
    const user = userEvent.setup();
    let loggedIn = true;
    let logoutCalled = false;
    server.use(
      http.get(ME, () =>
        loggedIn ? HttpResponse.json(makeIdentity()) : new HttpResponse(null, { status: 401 }),
      ),
      http.get("/api/me/sessions", () => HttpResponse.json(makeSessionsMockup(new Date()))),
      http.post("/api/logout", () => {
        logoutCalled = true;
        loggedIn = false;
        return new HttpResponse(null, { status: 204 });
      }),
    );
    stubBootstrapNotNeeded();

    renderShellAt(["/admin/settings/account"]);

    // Tailwind's bare `hidden` is display:none until a breakpoint shows it again.
    const main = await screen.findByRole("main");
    const title = await within(main).findByRole("heading", { level: 1, name: "Account" });
    const header = title.closest("header");
    if (header === null) throw new Error("the Account title sits in a header");
    const logOut = await within(header).findByRole("button", { name: "Log out" });
    expect(logOut.closest(".hidden"), "Log out shows at phone widths").toBeNull();
    await user.click(logOut);

    await waitFor(() => expect(logoutCalled).toBe(true));
    expect(await screen.findByRole("button", { name: "Sign in" })).toBeInTheDocument();
    expect(main).not.toBeInTheDocument();
    await waitFor(() => expect(screen.getByTestId("location")).toHaveTextContent(/^\/admin$/));
  });

  it("mounts the shell after a successful password login", async () => {
    const user = userEvent.setup();
    let valid = false;
    server.use(
      http.get(ME, () =>
        valid ? HttpResponse.json(makeIdentity()) : new HttpResponse(null, { status: 401 }),
      ),
      http.get("/api/bootstrap/status", () => HttpResponse.json({ needed: false })),
      http.post("/api/login", () => {
        valid = true;
        return new HttpResponse(null, { status: 200 });
      }),
    );

    renderAdminShell(["/admin"]);

    await user.type(await screen.findByLabelText(/username/i), "op");
    await user.type(screen.getByLabelText(/password/i), "pw");
    // Without the cookie a successful sign-in leaves, the guard withholds onAuthenticated.
    setCsrfCookie();
    await user.click(screen.getByRole("button", { name: /sign in/i }));

    expect(await screen.findByRole("navigation", { name: "Primary" })).toBeInTheDocument();
  });

  it("shows a retryable error distinct from the login screen on a non-401 failure", async () => {
    stubMe(500);

    renderAdminShell();

    const alert = await screen.findByRole("alert");
    expect(within(alert).getByRole("button", { name: /retry/i })).toBeInTheDocument();
    expect(screen.queryByLabelText(/password/i)).not.toBeInTheDocument();
  });

  it("does not open the WebSocket while unauthenticated", async () => {
    const sockets = installSocket();
    stubMe(401);
    stubBootstrapNotNeeded();

    renderAdminShell();

    await screen.findByLabelText(/password/i);
    expect(sockets.instances).toHaveLength(0);
  });

  it("opens the WebSocket once identity resolves", async () => {
    const sockets = installSocket();
    stubMe(200);

    renderAdminShell(["/admin"]);

    await screen.findByRole("navigation", { name: "Primary" });
    await waitFor(() => expect(sockets.instances.length).toBeGreaterThan(0));
  });
});

describe("AdminShell sidebar, tab bar and page", () => {
  beforeEach(() => {
    localStorage.clear();
    installSocket();
    stubMe(200);
  });
  afterEach(() => {
    vi.unstubAllGlobals();
    // The palette tests flip the shared (singleton) palette flag; reset it so the
    // now-mounted CommandPaletteHost doesn't leak an open palette into a later test.
    useUiStore.getState().setCommandPaletteOpen(false);
  });

  it("lets the document scroll, with no fixed-height frame or inner scroller around main", async () => {
    renderAdminShell(["/admin"]);

    const main = await screen.findByRole("main");
    // A viewport-tall frame with its own scroller leaves the page bottom under
    // the iOS toolbar; the window must be the one scroller.
    const pinned = /(^|\s)(h-screen|h-dvh|h-svh|overflow-(?!visible|clip|x-clip|y-clip)\S+)(\s|$)/;
    for (let el: HTMLElement | null = main; el && el !== document.body; el = el.parentElement) {
      expect(el.className, `<${el.tagName.toLowerCase()} class="${el.className}">`).not.toMatch(
        pinned,
      );
    }
  });

  it("selects the section of a detail page in both navigations", async () => {
    renderAdminShell(["/admin/movies/12"]);

    const sidebar = await screen.findByRole("navigation", { name: "Primary" });
    const tabs = screen.getByRole("navigation", { name: "Tabs" });
    for (const nav of [sidebar, tabs]) {
      expect(within(nav).getByRole("link", { name: "Movies" })).toHaveAttribute(
        "aria-current",
        "page",
      );
      expect(within(nav).getByRole("link", { name: "Home" })).not.toHaveAttribute("aria-current");
    }
  });

  it("hides the tab bar on a task screen and brings it back once the task is left", async () => {
    const user = userEvent.setup();
    renderShellAt(["/admin/task"]);

    const leave = await screen.findByRole("link", { name: "Leave the task" });
    expect(screen.queryByRole("navigation", { name: "Tabs" })).toBeNull();
    expect(screen.getByRole("main")).toHaveClass("pb-0");
    await user.click(leave);
    expect(await screen.findByText("Movies page")).toBeInTheDocument();
    expect(screen.getByRole("navigation", { name: "Tabs" })).toBeInTheDocument();
  });

  it("navigates to Home from the tab bar", async () => {
    const user = userEvent.setup();
    renderAdminShell(["/admin/movies"]);

    const tabs = await screen.findByRole("navigation", { name: "Tabs" });
    await user.click(within(tabs).getByRole("link", { name: "Home" }));

    expect(await screen.findByText("Home page")).toBeInTheDocument();
  });

  it("shows the pending request count on Requests in the sidebar and the tab bar", async () => {
    server.use(
      http.get("/api/admin/requests", () =>
        HttpResponse.json([makeAdminRequestView({ id: 1 }), makeAdminRequestView({ id: 2 })]),
      ),
    );
    renderAdminShell(["/admin"]);

    const sidebar = await screen.findByRole("navigation", { name: "Primary" });
    const tabs = screen.getByRole("navigation", { name: "Tabs" });
    for (const nav of [sidebar, tabs]) {
      await waitFor(() =>
        expect(within(nav).getByRole("link", { name: /Requests/ })).toHaveTextContent("Requests2"),
      );
    }
  });

  it("shows no count on Requests while nothing is pending", async () => {
    renderAdminShell(["/admin"]);

    const sidebar = await screen.findByRole("navigation", { name: "Primary" });
    expect(within(sidebar).getByRole("link", { name: "Requests" })).toHaveTextContent(/^Requests$/);
  });

  it("opens the command palette from a list page's phone title row", async () => {
    const user = userEvent.setup();
    renderShellAt(["/admin/requests"]);

    const main = await screen.findByRole("main");
    const search = await within(main).findByRole("button", { name: "Open search" });
    expect(search.closest(".hidden"), "the button shows at phone widths").toBeNull();

    await user.click(search);
    expect(useUiStore.getState().commandPaletteOpen).toBe(true);
  });

  it.each([
    ["a detail page", "/admin/movies/12", "Blade Runner"],
    ["a Settings section", "/admin/settings/account", "Account"],
  ])("draws no phone search on %s, which has a back link", async (_, path, title) => {
    server.use(http.get("/api/me/sessions", () => HttpResponse.json([])));
    renderShellAt([path]);

    const main = await screen.findByRole("main");
    await within(main).findByRole("heading", { level: 1, name: title });
    expect(within(main).queryByRole("button", { name: "Open search" })).toBeNull();
  });

  it("hides a list page's phone search from lg, where the sidebar's field replaces it", async () => {
    renderShellAt(["/admin/requests"]);

    const main = await screen.findByRole("main");
    const search = await within(main).findByRole("button", { name: "Open search" });
    expect(search.closest(".lg\\:hidden")).not.toBeNull();
  });

  it("opens the command palette from the sidebar search field", async () => {
    const user = userEvent.setup();
    renderAdminShell(["/admin"]);
    await screen.findByRole("navigation", { name: "Primary" });

    await user.click(screen.getByRole("button", { name: "Open search" }));
    await waitFor(() => expect(useUiStore.getState().commandPaletteOpen).toBe(true));
  });

  it("opens the command palette flag via the ⌘K hotkey", async () => {
    const user = userEvent.setup();
    renderAdminShell(["/admin"]);
    await screen.findByRole("navigation", { name: "Primary" });

    const stored = () =>
      JSON.parse(localStorage.getItem("cider.ui") ?? "{}") as {
        state?: { commandPaletteOpen?: boolean };
      };
    expect(stored().state?.commandPaletteOpen ?? false).toBe(false);

    await user.keyboard("{Meta>}k{/Meta}");
    // commandPaletteOpen is transient (not persisted); assert via the store directly.
    await waitFor(() => expect(useUiStore.getState().commandPaletteOpen).toBe(true));
  });
});

const SELECTED = ["", "aria-[current=page]:"];
const OPEN = ["", "data-[state=open]:"];

async function renderedSidebar(): Promise<HTMLElement> {
  renderAdminShell(["/admin/movies"]);
  const nav = await screen.findByRole("navigation", { name: "Primary" });
  const sidebar = nav.closest("aside");
  if (!(sidebar instanceof HTMLElement)) {
    throw new Error("the primary navigation sits in the sidebar");
  }
  const account = within(sidebar).getByRole("button", { name: "Account menu" });
  await waitFor(() => expect(account).toHaveTextContent("operator"));
  return sidebar;
}

describe("AdminShell palette A contrast", () => {
  beforeEach(() => {
    localStorage.clear();
    installSocket();
    stubMe(200);
  });
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it("keeps the sidebar's items and search at AA at rest, hovered, focused and selected", async () => {
    const sidebar = await renderedSidebar();
    const selected = within(sidebar).getByRole("link", { name: "Movies" });
    const idle = within(sidebar).getByRole("link", { name: "Series" });
    expect(selected).toHaveAttribute("aria-current", "page");
    const search = within(sidebar).getByRole("button", { name: "Open search" });
    for (const [state, variants] of [...AT_REST_AND_HOVERED, ["focused", FOCUS_VISIBLE]] as const) {
      expectText(`sidebar item ${state}`, classesOf(idle), surfaceOf(idle), { variants });
      expectText(`sidebar item icon ${state}`, classesOf(idle), surfaceOf(idle), {
        variants: [...variants, "[&>svg]:"],
        floor: NON_TEXT,
      });
      expectText(`sidebar search ${state}`, classesOf(search), surfaceOf(search), { variants });
    }
    for (const [state, variants] of [
      ["selected", SELECTED],
      ["selected and hovered", [...SELECTED, "hover:"]],
    ] as const) {
      expectText(`sidebar item ${state}`, classesOf(selected), surfaceOf(selected), { variants });
      expectText(`sidebar item icon ${state}`, classesOf(selected), surfaceOf(selected), {
        variants: [...variants, "aria-[current=page]:[&>svg]:"],
        floor: NON_TEXT,
      });
    }
  });

  it("marks the selected sidebar item by its fill and colours, with no stripe at its edge", async () => {
    const sidebar = await renderedSidebar();
    const selected = within(sidebar).getByRole("link", { name: "Movies" });
    expect(selected).toHaveClass(
      "aria-[current=page]:bg-sidebar-accent",
      "aria-[current=page]:text-sidebar-accent-foreground",
    );
    expect(renderedEdgeStripes(sidebar)).toEqual([]);
  });

  it("keeps the Requests count at AA in the sidebar and the tab bar", async () => {
    server.use(
      http.get("/api/admin/requests", () => HttpResponse.json([makeAdminRequestView({ id: 1 })])),
    );
    renderAdminShell(["/admin/movies"]);
    for (const nav of ["Primary", "Tabs"]) {
      const bar = await screen.findByRole("navigation", { name: nav });
      const link = within(bar).getByRole("link", { name: /Requests/ });
      const badge = await within(link).findByText("1");
      expectText(`${nav} requests count`, classesOf(badge), surfaceOf(badge));
    }
  });

  it("keeps the user block's avatar, name and role at AA at rest, hovered, focused and open", async () => {
    const sidebar = await renderedSidebar();
    const account = within(sidebar).getByRole("button", { name: "Account menu" });
    const avatar = account.querySelector("[aria-hidden]");
    expectText("sidebar avatar", classesOf(avatar), surfaceOf(avatar));
    const name = within(account).getByText("operator");
    expect(within(account).getByText("admin")).toHaveClass("text-sidebar-foreground");
    for (const [state, variants] of [
      ["at rest", REST],
      ["hovered", HOVER],
      ["focused", FOCUS_VISIBLE],
      ["open", OPEN],
    ] as const) {
      expectText(`user block name ${state}`, classesOf(name), surfaceOf(name), { variants });
      expectCaption(
        `user block ${state}`,
        classesOf(account),
        "text-sidebar-foreground",
        surfaceOf(account),
        variants,
      );
    }
  });

  it("keeps the tab bar's labels and icons at AA, idle, focused and selected", async () => {
    renderAdminShell(["/admin/movies"]);
    const tabs = await screen.findByRole("navigation", { name: "Tabs" });
    const selected = within(tabs).getByRole("link", { name: "Movies" });
    const idle = within(tabs).getByRole("link", { name: "Series" });
    expect(selected).toHaveAttribute("aria-current", "page");
    for (const [state, variants] of [
      ["at rest", REST],
      ["focused", FOCUS_VISIBLE],
    ] as const) {
      expectText(`tab ${state}`, classesOf(idle), surfaceOf(idle), { variants });
      expectText(`tab icon ${state}`, classesOf(idle), surfaceOf(idle), {
        variants,
        floor: NON_TEXT,
      });
    }
    expectText("tab selected", classesOf(selected), surfaceOf(selected), { variants: SELECTED });
    expectText("tab icon selected", classesOf(selected), surfaceOf(selected), {
      variants: SELECTED,
      floor: NON_TEXT,
    });
  });

  it("marks the selected tab by its colour, with no stripe at the bar's edge", async () => {
    renderAdminShell(["/admin/movies"]);
    const tabs = await screen.findByRole("navigation", { name: "Tabs" });
    const selected = within(tabs).getByRole("link", { name: "Movies" });
    expect(selected).toHaveClass("aria-[current=page]:text-link");
    expect(renderedEdgeStripes(tabs)).toEqual([]);
  });

  it("keeps the skip link at AA when focused", async () => {
    renderAdminShell(["/admin"]);
    await screen.findByRole("navigation", { name: "Primary" });
    const skip = screen.getByRole("link", { name: "Skip to content" });
    expectText("skip link focused", classesOf(skip), surfaceOf(skip), { variants: ["", "focus:"] });
  });

  it("keeps the phone title-row search icon at 3:1, at rest, hovered and focused", async () => {
    renderShellAt(["/admin/requests"]);
    const main = await screen.findByRole("main");
    const search = await within(main).findByRole("button", { name: "Open search" });
    for (const [state, variants] of [...AT_REST_AND_HOVERED, ["focused", FOCUS_VISIBLE]] as const) {
      expectText(`phone search icon ${state}`, classesOf(search), surfaceOf(search), {
        variants,
        floor: NON_TEXT,
      });
    }
  });

  it("keeps Settings › Account's phone Log out at AA below lg, at rest, hovered and focused", async () => {
    server.use(
      http.get("/api/me/sessions", () => HttpResponse.json(makeSessionsMockup(new Date()))),
    );
    renderShellAt(["/admin/settings/account"]);
    const main = await screen.findByRole("main");
    const logOut = await within(main).findByRole("button", { name: "Log out" });
    for (const [state, variants] of [...AT_REST_AND_HOVERED, ["focused", FOCUS_VISIBLE]] as const) {
      expectText(`Account's phone log out ${state}`, classesOf(logOut), surfaceOf(logOut), {
        variants,
      });
    }
  });
});
