import { beforeEach, describe, expect, it, vi } from "vitest";
import { act, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";

import { ErrorBoundary } from "@/components/ErrorBoundary";
import { makeMeResponse } from "@/test/fixtures";
import { serveHome } from "@/test/home";
import { server } from "@/test/server";

type PartName = "admin" | "settings" | "portal";

let asked: PartName[];
let arrive: Record<PartName, () => void>;

// Each part's file arrives when the test says so, and is the real one.
function holdFiles(): void {
  const noted = (name: PartName) => {
    const arrival = new Promise<void>((resolve) => (arrive[name] = resolve));
    return async (original: () => Promise<object>) => {
      asked.push(name);
      await arrival;
      return original();
    };
  };
  vi.doMock("@/routes/admin/AdminRoutes", noted("admin"));
  vi.doMock("@/routes/admin/settings/SettingsRoutes", noted("settings"));
  vi.doMock("@/routes/request/PortalRoutes", noted("portal"));
}

async function open(path: string) {
  const [{ App }, { renderWithProviders }] = await Promise.all([
    import("@/App"),
    import("@/test/render"),
  ]);
  renderWithProviders(
    <ErrorBoundary>
      <App />
    </ErrorBoundary>,
    [path],
  );
  return userEvent.setup();
}

async function heading(name: string): Promise<HTMLElement> {
  return screen.findByRole("heading", { level: 1, name });
}

function servePortal(role: "admin" | "user"): void {
  server.use(
    http.get("/api/request/me", () => HttpResponse.json({ ...makeMeResponse(), role })),
    http.get("/api/request/me/requests", () => HttpResponse.json([])),
    http.get("/api/request/browse/*", () => HttpResponse.json([])),
  );
}

beforeEach(() => {
  asked = [];
  arrive = { admin: () => undefined, settings: () => undefined, portal: () => undefined };
  vi.resetModules();
  holdFiles();
  server.use(http.all("/api/*", () => new Promise<never>(() => {})));
  serveHome();
});

describe("while a part of the app is on its way", () => {
  it("shows the admin shell's silhouette", async () => {
    await open("/admin");
    expect(screen.getByTestId("shell-skeleton")).toBeInTheDocument();

    arrive.admin();

    expect(await heading("Home")).toBeInTheDocument();
    expect(screen.queryByTestId("shell-skeleton")).not.toBeInTheDocument();
  });

  it("keeps the admin shell on screen while Settings comes", async () => {
    arrive.admin();
    const user = await open("/admin");
    await heading("Home");

    await user.click(within(screen.getByRole("main")).getByRole("link", { name: "Settings" }));
    expect(within(screen.getByRole("main")).getByTestId("page-skeleton")).toBeInTheDocument();
    expect(screen.getAllByRole("navigation", { name: "Primary" })).not.toHaveLength(0);
    expect(screen.queryByTestId("shell-skeleton")).not.toBeInTheDocument();

    arrive.settings();

    expect(await heading("Settings")).toBeInTheDocument();
    expect(screen.queryByTestId("page-skeleton")).not.toBeInTheDocument();
  });

  it("shows the portal's own header over the identity check's silhouette", async () => {
    servePortal("user");
    await open("/request/browse");
    expect(screen.getByRole("link", { name: "cider home" })).toBeInTheDocument();
    expect(screen.getByRole("main").firstElementChild).toHaveAttribute("aria-busy", "true");

    arrive.portal();

    expect(await heading("Browse")).toBeInTheDocument();
  });

  it("shows the portal's sign-in with no header, as before its visitor is known", async () => {
    server.use(http.get("/api/request/me", () => new HttpResponse(null, { status: 401 })));
    await open("/request");
    expect(screen.getByRole("main")).toHaveAttribute("aria-busy", "true");
    expect(screen.queryByRole("link", { name: "cider home" })).not.toBeInTheDocument();

    arrive.portal();

    expect(await heading("Sign in to request movies and series")).toBeVisible();
  });
});

describe("a part whose file cider no longer holds", () => {
  it("shows the error screen", async () => {
    vi.spyOn(console, "error").mockImplementation(() => {});
    vi.doMock("@/routes/request/PortalRoutes", () => {
      throw new Error("Failed to fetch dynamically imported module");
    });
    await open("/request/browse");

    expect(await screen.findByRole("alert")).toHaveTextContent("This page stopped working.");
  });
});

describe("loading a part ahead", () => {
  let runIdle: (() => void)[];

  beforeEach(() => {
    runIdle = [];
    vi.stubGlobal("requestIdleCallback", (run: () => void) => runIdle.push(run));
  });

  async function whenIdle(): Promise<void> {
    await act(async () => runIdle.forEach((run) => run()));
  }

  it("fetches Settings and the portal once an admin page is idle", async () => {
    arrive.admin();
    await open("/admin");
    await heading("Home");
    expect(asked).toEqual(["admin"]);

    await whenIdle();

    expect(asked).toEqual(["admin", "settings", "portal"]);
  });

  it.each([
    ["the admin app for an administrator", "admin", ["portal", "admin"]],
    ["nothing for a household user", "user", ["portal"]],
  ] as const)("fetches %s once a portal page is idle", async (_what, role, parts) => {
    servePortal(role);
    arrive.portal();
    await open("/request/browse");
    await heading("Browse");

    await whenIdle();

    expect(asked).toEqual(parts);
  });

  it.each<[string, PartName[]]>([
    ["/", ["admin"]],
    ["/admin", ["admin"]],
    ["/admin/movies/3", ["admin"]],
    ["/admin/settings", ["admin", "settings"]],
    ["/admin/settings/library/scan", ["admin", "settings"]],
    ["/request", ["portal"]],
    ["/request/browse/movies/3", ["portal"]],
    ["/totally-not-a-route", []],
  ])("fetches what %s is made of before anything is drawn", async (path, parts) => {
    const { loadOpeningParts } = await import("@/routes/parts");

    loadOpeningParts(path);

    await vi.waitFor(() => expect(asked).toEqual(parts));
  });
});
