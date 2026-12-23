import { beforeEach, describe, expect, it, vi } from "vitest";
import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse, type JsonBodyType } from "msw";

import { makeMeResponse } from "@/test/fixtures";
import { serveHome } from "@/test/home";
import { server } from "@/test/server";

function serve(bodies: Readonly<Record<string, JsonBodyType>>): void {
  server.use(
    ...Object.entries(bodies).map(([path, body]) => http.get(path, () => HttpResponse.json(body))),
  );
}

// One page load: fresh modules, so no part of the app is there before the address asks for it.
async function openOnAFreshPage(path: string) {
  vi.resetModules();
  const [{ App }, { renderWithProviders }, { BrowserBack, Location }] = await Promise.all([
    import("@/App"),
    import("@/test/render"),
    import("@/test/where"),
  ]);
  renderWithProviders(
    <>
      <App />
      <Location />
      <BrowserBack />
    </>,
    [path],
  );
  return userEvent.setup();
}

async function title(name: string): Promise<HTMLElement> {
  return screen.findByRole("heading", { level: 1, name });
}

function mainPart() {
  return within(screen.getByRole("main"));
}

describe("a page whose part of the app was not there yet", () => {
  beforeEach(() => {
    server.use(http.all("/api/*", () => new Promise<never>(() => {})));
    serveHome();
  });

  it("takes the focus and names the tab when Settings is opened from Home", async () => {
    const user = await openOnAFreshPage("/admin");

    await title("Home");
    await user.click(mainPart().getByRole("link", { name: "Settings" }));

    const settings = await title("Settings");
    await waitFor(() => expect(settings).toHaveFocus());
    expect(document.title).toBe("Settings · cider");
  });

  it("takes the focus and names the tab when the portal is opened from Requests, and back", async () => {
    serve({
      "/api/users": [],
      "/api/request/me": { ...makeMeResponse(), role: "admin" },
      "/api/request/me/requests": [],
      "/api/request/browse/movies": [],
      "/api/request/browse/series": [],
    });
    const user = await openOnAFreshPage("/admin/requests");

    await user.click(await screen.findByRole("link", { name: /^Browse and request/ }));
    const browse = await title("Browse");
    await waitFor(() => expect(browse).toHaveFocus());
    expect(document.title).toBe("Browse · cider");

    await user.click(mainPart().getByRole("link", { name: "Requests" }));
    expect(document.title).toBe("Requests · cider");
    expect(screen.getByRole("link", { name: /^Browse and request/ })).toHaveFocus();
  });

  it("stands where it was scrolled when a settings page is gone back to", async () => {
    const drawnAt: [number, boolean][] = [];
    vi.stubGlobal("scrollTo", (_x: number, y: number) =>
      drawnAt.push([y, screen.queryByRole("heading", { level: 1, name: "Network" }) !== null]),
    );
    const user = await openOnAFreshPage("/admin/settings/network#local-network");
    await title("Network");
    act(() => {
      vi.stubGlobal("scrollY", 900);
      window.dispatchEvent(new Event("scroll"));
    });
    const [movies] = screen.getAllByRole("link", { name: "Movies" });
    await user.click(movies ?? document.body);
    await title("Movies");
    drawnAt.length = 0;

    await user.click(screen.getByRole("button", { name: "Browser back" }));

    expect(drawnAt).toEqual([[900, true]]);
    expect(document.title).toBe("Network · cider");
  });
});
