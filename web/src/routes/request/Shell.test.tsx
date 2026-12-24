import { describe, expect, it } from "vitest";
import { screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Route, Routes } from "react-router";
import { http, HttpResponse } from "msw";

import { renderedEdgeStripes } from "@/test/edge-stripes";
import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { apiError, makeEpisodesReady, makeMeResponse, makeRequestView } from "@/test/fixtures";
import { makePortalRequests } from "@/test/mockups/portal";
import { RequestShell } from "@/routes/request/Shell";
import { useDirtyRegistration } from "@/components/primitives/unsaved-changes";

function DirtyBrowse() {
  useDirtyRegistration("account.password", "Password", true);
  return <div>Browse content</div>;
}

function signedIn(requests = makePortalRequests()) {
  server.use(
    http.get("/api/request/me", () =>
      HttpResponse.json(makeMeResponse({ username: "owen", thumb_url: "https://plex.tv/a.png" })),
    ),
    http.get("/api/request/me/requests", () => HttpResponse.json(requests)),
  );
}

function renderShell(at = "/request/browse") {
  return renderWithProviders(
    <Routes>
      <Route path="/request" element={<RequestShell />}>
        <Route index element={<div>Login screen</div>} />
        <Route path="browse" element={<div>Browse content</div>} />
        <Route path="browse/series/:tvdbId" element={<div>Title content</div>} />
        <Route path="me" element={<div>My requests content</div>} />
        <Route path="account" element={<div>Account content</div>} />
      </Route>
    </Routes>,
    [at],
  );
}

const tabs = () => within(screen.getByRole("navigation", { name: "Tabs" }));
const header = () => within(screen.getByRole("navigation", { name: "Primary" }));

describe("RequestShell", () => {
  it("reaches My requests from the phone tab bar and the desktop header", async () => {
    signedIn();
    renderShell();

    const links = await screen.findAllByRole("link", { name: /My requests/ });
    expect(links.map((link) => link.getAttribute("href"))).toEqual(["/request/me", "/request/me"]);
    expect(tabs().getByRole("link", { name: /My requests/ })).toHaveAttribute(
      "href",
      "/request/me",
    );
    expect(header().getByRole("link", { name: /My requests/ })).toHaveAttribute(
      "href",
      "/request/me",
    );
  });

  it("lays out three tabs on the phone and Browse and My requests in the header", async () => {
    signedIn();
    renderShell();

    await screen.findByRole("navigation", { name: "Tabs" });
    expect(
      tabs()
        .getAllByRole("link")
        .map((link) => link.getAttribute("href")),
    ).toEqual(["/request/browse", "/request/me", "/request/account"]);
    expect(
      header()
        .getAllByRole("link")
        .map((link) => link.getAttribute("href")),
    ).toEqual(["/request/browse", "/request/me"]);
    expect(screen.getByRole("banner")).toHaveClass("h-16", "max-lg:hidden");
  });

  it("counts the requests still on their way on My requests", async () => {
    signedIn([
      ...makePortalRequests(),
      makeRequestView({ id: 20, status: "pending" }),
      makeRequestView({ id: 21, status: "declined" }),
      makeRequestView({
        id: 22,
        status: "completed",
        progress: { kind: "episodes", ...makeEpisodesReady(0, 7), download_progress: null },
      }),
      makeRequestView({ id: 23, status: "completed", progress: { kind: "gone" } }),
    ]);
    renderShell();

    // Three approved, one pending and a completed one with nothing ready yet; those that
    // arrived, are gone or were declined are not counted.
    await screen.findByRole("navigation", { name: "Tabs" });
    expect(await tabs().findByText("5")).toBeInTheDocument();
    expect(header().getByRole("link", { name: /My requests/ })).toHaveTextContent("My requests5");
  });

  it("shows no count when nothing is on its way", async () => {
    signedIn([makeRequestView({ id: 1, status: "completed" })]);
    renderShell();

    await screen.findByRole("navigation", { name: "Tabs" });
    expect(tabs().getByRole("link", { name: "My requests" })).toHaveTextContent(/^My requests$/);
  });

  it("selects the tab of the page shown, Browse for a title page", async () => {
    signedIn();
    renderShell("/request/browse/series/204");

    await screen.findByRole("navigation", { name: "Tabs" });
    expect(tabs().getByRole("link", { name: "Browse" })).toHaveAttribute("aria-current", "page");
    expect(header().getByRole("link", { name: "Browse" })).toHaveAttribute("aria-current", "page");
    expect(tabs().getByRole("link", { name: /My requests/ })).not.toHaveAttribute("aria-current");
  });

  it("selects My requests and Account on their pages", async () => {
    signedIn();
    const { unmount } = renderShell("/request/me");
    await screen.findByRole("navigation", { name: "Tabs" });
    expect(tabs().getByRole("link", { name: /My requests/ })).toHaveAttribute(
      "aria-current",
      "page",
    );
    unmount();

    renderShell("/request/account");
    await screen.findByRole("navigation", { name: "Tabs" });
    expect(tabs().getByRole("link", { name: "Account" })).toHaveAttribute("aria-current", "page");
    expect(header().getByRole("link", { name: "Browse" })).not.toHaveAttribute("aria-current");
  });

  it("marks the selected header link with its fill and the selected tab with its colour, no stripe", async () => {
    signedIn();
    renderShell("/request/me");

    const bar = await screen.findByRole("navigation", { name: "Tabs" });
    const link = header().getByRole("link", { name: /My requests/ });
    expect(link).toHaveAttribute("aria-current", "page");
    expect(link).toHaveClass("aria-[current=page]:bg-sidebar-accent");
    expect(tabs().getByRole("link", { name: /My requests/ })).toHaveClass(
      "aria-[current=page]:text-link",
    );
    expect(renderedEdgeStripes(bar)).toEqual([]);
    expect(renderedEdgeStripes(link)).toEqual([]);
  });

  it("draws the avatar as the initial, never the account's picture URL", async () => {
    signedIn();
    renderShell();

    const avatar = await screen.findByRole("button", { name: "Account menu" });
    expect(avatar.querySelector("img")).toBeNull();
    expect(avatar).toHaveTextContent("O");
    expect(document.querySelector('img[src^="https://plex.tv"]')).toBeNull();
  });

  it("pads the tab bar and the content for the device's insets", async () => {
    signedIn();
    renderShell();

    await screen.findByRole("navigation", { name: "Tabs" });
    expect(screen.getByRole("navigation", { name: "Tabs" })).toHaveClass(
      "pb-(--inset-bottom)",
      "pr-(--inset-right)",
      "pl-(--inset-left)",
    );
    expect(screen.getByRole("main")).toHaveClass(
      "pb-[calc(24px+var(--tab-bar-height)+var(--inset-bottom))]",
    );
  });

  it("shows no navigation before sign-in", async () => {
    server.use(http.get("/api/request/me", () => apiError(401, "unauthorized", "no")));
    renderShell("/request");

    expect(await screen.findByText("Login screen")).toBeInTheDocument();
    expect(screen.queryByRole("navigation")).not.toBeInTheDocument();
  });

  it("opens the sign-in screen with a skip link that focuses the main content", async () => {
    const user = userEvent.setup();
    server.use(http.get("/api/request/me", () => apiError(401, "unauthorized", "no")));
    renderShell("/request");
    await screen.findByText("Login screen");

    await user.tab();
    const skip = screen.getByRole("link", { name: "Skip to content" });
    expect(skip).toHaveFocus();
    await user.keyboard("{Enter}");
    const main = screen.getByRole("main");
    expect(main).toHaveAttribute("id", "main");
    expect(main).toHaveFocus();
  });

  it("opens an avatar menu holding Account and Log out", async () => {
    const user = userEvent.setup();
    signedIn();
    renderShell();

    await user.click(await screen.findByRole("button", { name: "Account menu" }));
    const items = await screen.findAllByRole("menuitem");
    expect(items.map((item) => item.textContent)).toEqual(["Account", "Log out"]);
  });

  it("opens the account page from the avatar menu", async () => {
    const user = userEvent.setup();
    signedIn();
    renderShell();

    await user.click(await screen.findByRole("button", { name: "Account menu" }));
    await user.click(await screen.findByRole("menuitem", { name: "Account" }));
    expect(await screen.findByText("Account content")).toBeInTheDocument();
  });

  it("logs out and redirects to the login route", async () => {
    const user = userEvent.setup();
    let loggedOut = false;
    signedIn();
    server.use(
      http.post("/api/request/logout", () => {
        loggedOut = true;
        return new HttpResponse(null, { status: 204 });
      }),
    );
    renderShell();

    await user.click(await screen.findByRole("button", { name: "Account menu" }));
    await user.click(await screen.findByRole("menuitem", { name: "Log out" }));

    await screen.findByText("Login screen");
    expect(loggedOut).toBe(true);
  });

  it("logs out over unsaved edits straight to the login route, with no discard prompt", async () => {
    const user = userEvent.setup();
    signedIn();
    server.use(http.post("/api/request/logout", () => new HttpResponse(null, { status: 204 })));

    renderWithProviders(
      <Routes>
        <Route path="/request" element={<RequestShell />}>
          <Route index element={<div>Login screen</div>} />
          <Route path="browse" element={<DirtyBrowse />} />
        </Route>
      </Routes>,
      ["/request/browse"],
    );

    await user.click(await screen.findByRole("button", { name: "Account menu" }));
    await user.click(await screen.findByRole("menuitem", { name: "Log out" }));

    expect(await screen.findByText("Login screen")).toBeInTheDocument();
    expect(
      screen.queryByRole("dialog", { name: "Discard unsaved changes?" }),
    ).not.toBeInTheDocument();
  });

  it("opens with a skip link that moves focus to the main content", async () => {
    const user = userEvent.setup();
    signedIn();
    renderShell();
    await screen.findByRole("button", { name: "Account menu" });

    await user.tab();
    const skip = screen.getByRole("link", { name: "Skip to content" });
    expect(skip).toHaveFocus();

    await user.keyboard("{Enter}");
    const main = screen.getByRole("main");
    expect(main).toHaveAttribute("id", "main");
    expect(main).toHaveFocus();
    expect(window.location.hash).toBe("");
  });
});
