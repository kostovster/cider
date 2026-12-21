import { useState } from "react";
import { afterEach, describe, expect, it } from "vitest";
import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Link, useLocation } from "react-router";
import { http, HttpResponse, ws } from "msw";
import { toast } from "sonner";

import { useUiStore } from "@/store";
import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { makeIdentity, makeMeResponse, makeSetupStatus } from "@/test/fixtures";
import { stubDesktop } from "@/test/music";
import { Location } from "@/test/where";
import { App } from "@/App";
import { useDirtyRegistration } from "@/components/primitives/unsaved-changes";

const queueSocket = ws.link(/\/ws$/);

describe("App admin catch-all", () => {
  it("redirects an unknown /admin/* path to Home", async () => {
    server.use(
      http.get("/api/me", () => HttpResponse.json(makeIdentity())),
      http.get("/api/admin/requests", () => HttpResponse.json([])),
      http.get("/api/setup/status", () =>
        HttpResponse.json(makeSetupStatus({ completed_at: 1_700_000_000 })),
      ),
      queueSocket.addEventListener("connection", () => {}),
      // Handled but pending: Home mounts in its skeleton, so the redirect is
      // what we assert, not Home's render.
      http.get("/api/home", () => new Promise<never>(() => {})),
    );

    renderWithProviders(
      <>
        <App />
        <Location />
      </>,
      ["/admin/music"],
    );

    await waitFor(() => expect(screen.getByTestId("location").textContent).toBe("/admin"));
  });
});

describe("App top-level catch-all", () => {
  it("renders a not-found view instead of a blank page for an unknown URL", async () => {
    renderWithProviders(<App />, ["/totally-not-a-route"]);

    expect(await screen.findByText(/page not found/i)).toBeInTheDocument();
  });

  it("offers a route into both the admin surface and the request portal", async () => {
    renderWithProviders(<App />, ["/totally-not-a-route"]);

    expect(await screen.findByRole("link", { name: /go to home/i })).toHaveAttribute(
      "href",
      "/admin",
    );
    expect(screen.getByRole("link", { name: /request a title/i })).toHaveAttribute(
      "href",
      "/request",
    );
  });

  it("keeps an unknown /request/* path inside the portal", async () => {
    server.use(
      http.get("/api/request/me", () => HttpResponse.json(makeMeResponse())),
      http.get("/api/request/me/requests", () => HttpResponse.json([])),
    );

    renderWithProviders(<App />, ["/request/nope"]);

    expect(await screen.findByText(/page not found/i)).toBeInTheDocument();
    expect(screen.getByRole("link", { name: /browse titles/i })).toHaveAttribute(
      "href",
      "/request/browse",
    );
  });
});

function DirtyForm() {
  const [edited, setEdited] = useState(false);
  useDirtyRegistration("plex.plex-server", "Metadata", edited);
  return (
    <>
      <label>
        <input type="checkbox" checked={edited} onChange={(e) => setEdited(e.target.checked)} />
        Edit metadata
      </label>
      <Link to="/admin/settings/indexers">Old indexers link</Link>
    </>
  );
}

// A dirty source that lives only on the account page, as a page's form does.
function DirtyOnAccount() {
  return useLocation().pathname === "/admin/settings/account" ? <DirtyForm /> : null;
}

describe("App legacy settings redirects", () => {
  it.each([
    ["connections", "/admin/settings/sources", ""],
    ["indexers", "/admin/settings/sources", "#indexers"],
    ["download-clients", "/admin/settings/downloading", "#download-clients"],
    ["webhooks", "/admin/settings/network", "#local-network"],
    ["root-folders", "/admin/settings/library", "#root-folders"],
    ["profiles", "/admin/settings/quality", ""],
    ["quality-profiles", "/admin/settings/quality", "#quality-profiles"],
    ["metadata-profiles", "/admin/settings/quality", "#metadata-profiles"],
    ["users", "/admin/settings/access", "#users"],
    ["does-not-exist", "/admin/settings", ""],
  ])("sends /admin/settings/%s to %s%s", async (from, pathname, hash) => {
    server.use(
      http.get("/api/me", () => HttpResponse.json(makeIdentity())),
      queueSocket.addEventListener("connection", () => {}),
      http.all("/api/*", () => new Promise<never>(() => {})),
    );

    renderWithProviders(
      <>
        <App />
        <Location />
      </>,
      [`/admin/settings/${from}`],
    );

    await waitFor(() =>
      expect(screen.getByTestId("location").textContent).toBe(`${pathname}${hash}`),
    );
  });

  it("follows a legacy redirect after Discard and leave from a dirty page", async () => {
    const user = userEvent.setup();
    stubDesktop();
    server.use(
      http.get("/api/me", () => HttpResponse.json(makeIdentity())),
      // The landed page's own fetches stay pending: the redirect is the assertion.
      queueSocket.addEventListener("connection", () => {}),
      http.all("/api/*", () => new Promise<never>(() => {})),
    );

    renderWithProviders(
      <>
        <App />
        <DirtyOnAccount />
        <Location />
      </>,
      ["/admin/settings/account"],
    );

    await screen.findByRole("heading", { name: "Account" });
    await user.click(screen.getByLabelText("Edit metadata"));
    await user.click(screen.getByRole("link", { name: "Old indexers link" }));
    await user.click(await screen.findByRole("button", { name: "Discard and leave" }));

    await waitFor(() =>
      expect(screen.getByTestId("location").textContent).toBe("/admin/settings/sources#indexers"),
    );
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });
});

describe("App settings pages the phone pushes", () => {
  it.each([
    ["library/browse-roots", "/admin/settings/library", "#browse-roots"],
    ["library/cleanup", "/admin/settings/library", "#cleanup"],
    ["library/scan", "/admin/settings/library", "#library-scan"],
    ["library/root-folders/3", "/admin/settings/library", "#root-folders"],
    ["account/password", "/admin/settings/account", "#password"],
  ])("opens /admin/settings/%s from lg at %s%s", async (from, pathname, hash) => {
    stubDesktop();
    server.use(
      http.get("/api/me", () => HttpResponse.json(makeIdentity())),
      queueSocket.addEventListener("connection", () => {}),
      http.all("/api/*", () => new Promise<never>(() => {})),
    );

    renderWithProviders(
      <>
        <App />
        <Location />
      </>,
      [`/admin/settings/${from}`],
    );

    await waitFor(() =>
      expect(screen.getByTestId("location").textContent).toBe(`${pathname}${hash}`),
    );
  });
});

const PORTAL_USER = { id: 4, username: "ivan", role: "user", auto_approve: false };

async function changePassword(currentPassword: string) {
  const user = userEvent.setup();
  await user.type(await screen.findByLabelText("Current password"), currentPassword);
  await user.type(screen.getByLabelText("New password"), "new-pass");
  await user.type(screen.getByLabelText("Confirm new password"), "new-pass");
  await user.click(screen.getByRole("button", { name: "Change password" }));
}

describe("App account routes", () => {
  it.each([
    ["/admin/settings/profile", ""],
    ["/admin/account", ""],
    ["/admin/account#appearance", "#appearance"],
  ])("sends %s to Settings › Account, keeping its anchor", async (from, hash) => {
    server.use(
      http.get("/api/me", () => HttpResponse.json(makeIdentity())),
      queueSocket.addEventListener("connection", () => {}),
      http.all("/api/*", () => new Promise<never>(() => {})),
    );

    renderWithProviders(
      <>
        <App />
        <Location />
      </>,
      [from],
    );

    await waitFor(() =>
      expect(screen.getByTestId("location").textContent).toBe(`/admin/settings/account${hash}`),
    );
    expect(await screen.findByRole("heading", { name: "Account" })).toBeInTheDocument();
  });

  it("sends the operator to the login screen when the session expired before a password change", async () => {
    stubDesktop();
    let alive = true;
    server.use(
      http.get("/api/me", () =>
        alive ? HttpResponse.json(makeIdentity()) : new HttpResponse(null, { status: 401 }),
      ),
      http.get("/api/bootstrap/status", () => HttpResponse.json({ needed: false })),
      http.post("/api/me/password", () => {
        alive = false;
        return new HttpResponse(null, { status: 401 });
      }),
      queueSocket.addEventListener("connection", () => {}),
      http.all("/api/*", () => new Promise<never>(() => {})),
    );

    renderWithProviders(<App />, ["/admin/settings/account#password"]);
    await changePassword("old-pass");

    expect(await screen.findByText("Sign in to cider")).toBeInTheDocument();
    expect(screen.queryByText("Current password is incorrect")).not.toBeInTheDocument();
  });

  it("lands the operator on the admin login with no discard prompt after a password change", async () => {
    stubDesktop();
    let alive = true;
    server.use(
      http.get("/api/me", () =>
        alive ? HttpResponse.json(makeIdentity()) : new HttpResponse(null, { status: 401 }),
      ),
      http.get("/api/bootstrap/status", () => HttpResponse.json({ needed: false })),
      http.post("/api/me/password", () => {
        alive = false;
        return new HttpResponse(null, { status: 200 });
      }),
      queueSocket.addEventListener("connection", () => {}),
      http.all("/api/*", () => new Promise<never>(() => {})),
    );

    renderWithProviders(
      <>
        <App />
        <Location />
      </>,
      ["/admin/settings/account#password"],
    );
    await changePassword("old-pass");

    expect(await screen.findByText("Sign in to cider")).toBeInTheDocument();
    await waitFor(() => expect(screen.getByTestId("location").textContent).toBe("/admin"));
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });

  it("marks the operator's current password incorrect on a 401 while the session is live", async () => {
    stubDesktop();
    server.use(
      http.get("/api/me", () => HttpResponse.json(makeIdentity())),
      http.post("/api/me/password", () => new HttpResponse(null, { status: 401 })),
      queueSocket.addEventListener("connection", () => {}),
      http.all("/api/*", () => new Promise<never>(() => {})),
    );

    renderWithProviders(<App />, ["/admin/settings/account#password"]);
    await changePassword("wrong-pass");

    expect(await screen.findByText("Current password is incorrect")).toBeInTheDocument();
    expect(screen.queryByText("Sign in to cider")).not.toBeInTheDocument();
  });

  it("lets a signed-in portal user reach their account page", async () => {
    server.use(
      http.get("/api/request/me", () => HttpResponse.json(PORTAL_USER)),
      http.get("/api/request/me/requests", () => HttpResponse.json([])),
    );

    renderWithProviders(<App />, ["/request/account"]);

    const profile = await screen.findByRole("region", { name: "Profile" });
    expect(within(profile).getByText("Household")).toBeInTheDocument();
  });

  it("lands a portal user on the portal login with no discard prompt after a password change", async () => {
    let alive = true;
    server.use(
      http.get("/api/request/me", () =>
        alive ? HttpResponse.json(PORTAL_USER) : new HttpResponse(null, { status: 401 }),
      ),
      http.get("/api/request/me/requests", () => HttpResponse.json([])),
      http.post("/api/me/password", () => {
        alive = false;
        return new HttpResponse(null, { status: 200 });
      }),
    );

    renderWithProviders(
      <>
        <App />
        <Location />
      </>,
      ["/request/account"],
    );
    await changePassword("old-pass");

    expect(await screen.findByRole("button", { name: "Sign in" })).toBeInTheDocument();
    expect(screen.getByTestId("location").textContent).toBe("/request");
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Log out" })).not.toBeInTheDocument();
  });
});

describe("App portal sign-in", () => {
  it("draws the portal sign-in as its own page, outside the portal's header", async () => {
    server.use(http.get("/api/request/me", () => new HttpResponse(null, { status: 401 })));

    renderWithProviders(<App />, ["/request"]);

    expect(
      await screen.findByRole("heading", { name: "Sign in to request movies and series" }),
    ).toBeVisible();
    expect(screen.getAllByRole("main")).toHaveLength(1);
    expect(screen.queryByRole("link", { name: "cider home" })).not.toBeInTheDocument();
  });
});

describe("App toasts", () => {
  afterEach(() => {
    useUiStore.setState({ systemDark: false });
    useUiStore.getState().setTheme("system");
  });

  async function showToast(): Promise<HTMLElement> {
    renderWithProviders(<App />, ["/totally-not-a-route"]);
    toast.success("Request approved");
    await screen.findByText("Request approved");
    return within(screen.getByRole("region", { name: /notifications/i })).getByRole("list");
  }

  it("draws a toast light in the light theme", async () => {
    useUiStore.getState().setTheme("light");

    expect(await showToast()).toHaveAttribute("data-theme", "light");
  });

  it("draws a toast dark in the dark theme", async () => {
    useUiStore.getState().setTheme("dark");

    expect(await showToast()).toHaveAttribute("data-theme", "dark");
  });

  it("draws a toast dark in the system theme while the OS is dark", async () => {
    useUiStore.setState({ systemDark: true });
    useUiStore.getState().setTheme("system");

    expect(await showToast()).toHaveAttribute("data-theme", "dark");
  });

  it("redraws a showing toast in the theme chosen while it shows", async () => {
    useUiStore.getState().setTheme("light");
    const toasts = await showToast();

    act(() => useUiStore.getState().setTheme("dark"));

    expect(toasts).toHaveAttribute("data-theme", "dark");
  });
});
