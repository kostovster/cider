import { describe, expect, it } from "vitest";
import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";

import type { JellyfinSettingsView } from "@/lib/api";
import { stubDesktop } from "@/test/music";
import { JELLYFIN_MOCKUP } from "@/test/quality-servers";
import { server } from "@/test/server";
import { renderRestartingCard } from "@/test/restarting-card";
import { JellyfinCard, type JellyfinCardProps } from "@/routes/admin/settings/JellyfinCard";
import { apiError } from "@/test/fixtures";
import { allowedRow, GUARD_SENTENCE, serveHomeSwitch } from "@/test/home-network";

const CONNECTED: JellyfinSettingsView = {
  url: "http://192.0.2.10:8096",
  has_api_key: true,
  updated_at: 1_762_000_000,
};

const KEY_REJECTED =
  "Jellyfin did not accept this API key. Create one in Jellyfin under Dashboard, API Keys, and paste it here.";

type Body = Record<string, unknown>;

function serve({
  settings = JELLYFIN_MOCKUP,
  verdict = { status: "healthy" },
}: {
  settings?: JellyfinSettingsView;
  verdict?: { status: string; detail?: string };
} = {}) {
  const probes: Body[] = [];
  const puts: Body[] = [];
  let gets = 0;
  server.use(
    http.get("/api/jellyfin-settings", () => {
      gets += 1;
      return HttpResponse.json(settings);
    }),
    http.post("/api/jellyfin-settings/test", async ({ request }) => {
      probes.push((await request.json()) as Body);
      return HttpResponse.json(verdict);
    }),
    http.put("/api/jellyfin-settings", async ({ request }) => {
      puts.push((await request.json()) as Body);
      return HttpResponse.json(settings);
    }),
  );
  return { probes, puts, gets: () => gets };
}

function renderCard(props: JellyfinCardProps = {}) {
  return renderRestartingCard(<JellyfinCard {...props} />);
}

describe("JellyfinCard", () => {
  it("reads Not connected with Connect from lg, probing nothing", async () => {
    stubDesktop();
    const calls = serve();
    renderCard();

    expect(await screen.findByText("Not connected")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Connect Jellyfin" })).toHaveAttribute(
      "aria-expanded",
      "false",
    );
    expect(screen.queryByLabelText("Jellyfin API key")).toBeNull();
    expect(calls.probes).toEqual([]);
  });

  it("probes a saved connection and reads Connected, with Edit in place of Connect", async () => {
    stubDesktop();
    const calls = serve({ settings: CONNECTED });
    renderCard();

    expect(await screen.findAllByText("Connected")).not.toHaveLength(0);
    expect(screen.getByRole("button", { name: "Edit Jellyfin" })).toBeInTheDocument();
    expect(calls.probes).toEqual([{ url: "http://192.0.2.10:8096" }]);
  });

  it("puts a failing connection's reason under its row", async () => {
    serve({ settings: CONNECTED, verdict: { status: "unhealthy", detail: KEY_REJECTED } });
    renderCard();

    expect(await screen.findByText("Can't connect")).toBeInTheDocument();
    expect(screen.getByText(KEY_REJECTED)).toBeInTheDocument();
  });

  it("on the phone the row opens the server and key, and Test probes them as typed", async () => {
    const user = userEvent.setup();
    const calls = serve();
    renderCard();

    await user.click(await screen.findByRole("button", { name: /^Jellyfin/ }));
    await user.type(screen.getByRole("textbox", { name: "Server" }), "http://192.0.2.10:8096");
    await user.type(screen.getByLabelText("Jellyfin API key"), "key-1");
    await user.click(screen.getByRole("button", { name: "Test" }));

    expect(await screen.findAllByText("Connected")).not.toHaveLength(0);
    expect(calls.probes).toEqual([{ url: "http://192.0.2.10:8096", api_key: "key-1" }]);
    expect(calls.puts).toEqual([]);
  });

  it("connects through Save and restart, then says cider is back", async () => {
    stubDesktop();
    const user = userEvent.setup();
    const calls = serve();
    renderCard();

    await user.click(await screen.findByRole("button", { name: "Connect Jellyfin" }));
    await user.type(screen.getByRole("textbox", { name: "Server" }), "http://192.0.2.10:8096");
    await user.type(screen.getByLabelText("Jellyfin API key"), "key-1");
    await user.click(screen.getByRole("button", { name: "Save and restart" }));

    expect(await screen.findByText("cider is back")).toBeInTheDocument();
    expect(calls.puts).toEqual([{ url: "http://192.0.2.10:8096", api_key: "key-1" }]);
  });

  it("probes the server just saved once cider is back, not the one it replaced", async () => {
    stubDesktop();
    const user = userEvent.setup();
    const NEW_URL = "http://192.0.2.99:8096";
    let stored: JellyfinSettingsView = { ...CONNECTED };
    const probes: Body[] = [];
    server.use(
      http.get("/api/jellyfin-settings", () => HttpResponse.json(stored)),
      http.post("/api/jellyfin-settings/test", async ({ request }) => {
        const body = (await request.json()) as Body;
        probes.push(body);
        // Only the newly saved server answers; the old one is gone.
        return HttpResponse.json(
          body.url === NEW_URL
            ? { status: "healthy" }
            : { status: "unhealthy", detail: KEY_REJECTED },
        );
      }),
      http.put("/api/jellyfin-settings", async ({ request }) => {
        const body = (await request.json()) as { url: string };
        stored = { ...stored, url: body.url };
        return HttpResponse.json(stored);
      }),
    );
    renderCard();
    await user.click(await screen.findByRole("button", { name: "Edit Jellyfin" }));
    await waitFor(() => expect(probes).toHaveLength(1));

    const url = screen.getByRole("textbox", { name: "Server" });
    await user.clear(url);
    await user.type(url, NEW_URL);
    await user.type(screen.getByLabelText("Jellyfin API key"), "key-2");
    await user.click(screen.getByRole("button", { name: "Save and restart" }));
    await screen.findByText("cider is back");

    await waitFor(() => expect(probes.at(-1)).toEqual({ url: NEW_URL }));
    expect(await screen.findAllByText("Connected")).not.toHaveLength(0);
  });

  it("drops an earlier Test's verdict after a save that replaces only the API key", async () => {
    stubDesktop();
    const user = userEvent.setup();
    server.use(
      http.get("/api/jellyfin-settings", () => HttpResponse.json(CONNECTED)),
      http.post("/api/jellyfin-settings/test", async ({ request }) => {
        const body = (await request.json()) as { api_key?: string };
        return HttpResponse.json(
          body.api_key === "bad-key"
            ? { status: "unhealthy", detail: KEY_REJECTED }
            : { status: "healthy" },
        );
      }),
      http.put("/api/jellyfin-settings", () => HttpResponse.json(CONNECTED)),
    );
    renderCard();
    await user.click(await screen.findByRole("button", { name: "Edit Jellyfin" }));
    await screen.findAllByText("Connected");

    const key = screen.getByLabelText("Jellyfin API key");
    await user.type(key, "bad-key");
    await user.click(screen.getByRole("button", { name: "Test" }));
    await screen.findAllByText("Can't connect");
    await user.clear(key);
    await user.type(key, "good-key");
    await user.click(screen.getByRole("button", { name: "Save and restart" }));
    await screen.findByText("cider is back");

    await waitFor(() => expect(screen.queryAllByText("Can't connect")).toHaveLength(0));
    expect(screen.queryByText(KEY_REJECTED)).toBeNull();
  });

  it("reads the server just saved after a restart, not an earlier Test", async () => {
    stubDesktop();
    const user = userEvent.setup();
    const BAD = "http://192.0.2.66:8096";
    let stored: JellyfinSettingsView = { ...CONNECTED };
    server.use(
      http.get("/api/jellyfin-settings", () => HttpResponse.json(stored)),
      http.post("/api/jellyfin-settings/test", async ({ request }) => {
        const body = (await request.json()) as Body;
        return HttpResponse.json(
          body.url === CONNECTED.url
            ? { status: "healthy" }
            : { status: "unhealthy", detail: KEY_REJECTED },
        );
      }),
      http.put("/api/jellyfin-settings", async ({ request }) => {
        const body = (await request.json()) as { url: string };
        stored = { ...stored, url: body.url };
        return HttpResponse.json(stored);
      }),
    );
    renderCard();
    await user.click(await screen.findByRole("button", { name: "Edit Jellyfin" }));
    await screen.findAllByText("Connected");

    await user.click(screen.getByRole("button", { name: "Test" }));
    await waitFor(() => expect(screen.getByRole("button", { name: "Test" })).toBeEnabled());
    const url = screen.getByRole("textbox", { name: "Server" });
    await user.clear(url);
    await user.type(url, BAD);
    await user.type(screen.getByLabelText("Jellyfin API key"), "key-2");
    await user.click(screen.getByRole("button", { name: "Save and restart" }));
    await screen.findByText("cider is back");

    expect(await screen.findByText("Can't connect")).toBeInTheDocument();
  });

  it("keeps a saved key by leaving a blank one out, and sends null to remove it", async () => {
    stubDesktop();
    const user = userEvent.setup();
    const calls = serve({ settings: CONNECTED });
    renderCard();

    await user.click(await screen.findByRole("button", { name: "Edit Jellyfin" }));
    await user.clear(screen.getByRole("textbox", { name: "Server" }));
    await user.click(screen.getByRole("button", { name: "Save and restart" }));
    await screen.findByText("cider is back");
    expect(calls.puts[0]).toEqual({ url: null });

    // A save closes the pane; Edit opens it again.
    await user.click(await screen.findByRole("button", { name: /^(Edit|Connect) Jellyfin$/ }));
    await user.click(screen.getByRole("checkbox", { name: "Clear Jellyfin API key" }));
    await user.click(screen.getByRole("button", { name: "Save and restart" }));
    await waitFor(() => expect(calls.puts).toHaveLength(2));
    expect(calls.puts[1]).toMatchObject({ api_key: null });
    // The first save's notice may still be up, so only the closed pane says this restart is over.
    await screen.findByRole("button", { name: /^(Edit|Connect) Jellyfin$/ });
  });

  it("re-reads the row from the API before the PUT", async () => {
    const user = userEvent.setup();
    const calls = serve();
    renderCard();

    await user.click(await screen.findByRole("button", { name: /^Jellyfin/ }));
    await user.type(screen.getByRole("textbox", { name: "Server" }), "http://192.0.2.10:8096");
    const before = calls.gets();
    await user.click(screen.getByRole("button", { name: "Save and restart" }));

    await waitFor(() => expect(calls.puts).toHaveLength(1));
    expect(calls.gets()).toBeGreaterThan(before);
    await screen.findByText("cider is back");
  });

  it("shows the server's 400 in the save bar", async () => {
    const user = userEvent.setup();
    serve();
    server.use(
      http.put("/api/jellyfin-settings", () => apiError(400, "bad_request", KEY_REJECTED)),
    );
    renderCard();

    await user.click(await screen.findByRole("button", { name: /^Jellyfin/ }));
    await user.type(screen.getByRole("textbox", { name: "Server" }), "http://192.0.2.10:8096");
    await user.click(screen.getByRole("button", { name: "Save and restart" }));

    expect(await screen.findByRole("alert")).toHaveTextContent(KEY_REJECTED);
  });

  it("registers under plex.jellyfin-server by default and under the wizard's id when given", async () => {
    const user = userEvent.setup();
    serve();
    renderCard({ guardId: "wizard.jellyfin-server" });

    await user.click(await screen.findByRole("button", { name: /^Jellyfin/ }));
    await user.type(screen.getByRole("textbox", { name: "Server" }), "h");

    await waitFor(() =>
      expect(screen.getByRole("status", { name: "Dirty sources" })).toHaveTextContent(
        /^wizard\.jellyfin-server$/,
      ),
    );
  });

  it("a save refused for the home network asks for it once, and saves once it is allowed", async () => {
    stubDesktop();
    const user = userEvent.setup();
    serve();
    const home = serveHomeSwitch();
    const saves: string[] = [];
    server.use(
      http.put("/api/jellyfin-settings", () =>
        home.answer(() => {
          saves.push("saved");
          return HttpResponse.json(JELLYFIN_MOCKUP);
        }),
      ),
    );
    renderCard();

    await user.click(await screen.findByRole("button", { name: "Connect Jellyfin" }));
    await user.type(screen.getByRole("textbox", { name: "Server" }), "http://localhost:8096");
    await user.type(screen.getByLabelText("Jellyfin API key"), "key-1");
    await user.click(screen.getByRole("button", { name: "Save and restart" }));

    expect(await screen.findByText("Allow your home network first.")).toBeInTheDocument();
    expect(screen.getByText(/is the machine cider runs on\./)).toHaveTextContent(
      "localhost is the machine cider runs on. cider may not reach it yet.",
    );
    expect(screen.queryByText(GUARD_SENTENCE)).toBeNull();

    await user.click(screen.getByRole("button", { name: "Allow home network" }));

    expect(await screen.findByText("cider is back")).toBeInTheDocument();
    expect(home.puts).toEqual([allowedRow()]);
    expect(saves).toEqual(["saved"]);
    expect(screen.queryByText("Allow your home network first.")).toBeNull();
  });

  it("says a failed load failed, and Retry loads the row", async () => {
    const user = userEvent.setup();
    let fail = true;
    serve();
    server.use(
      http.get("/api/jellyfin-settings", () =>
        fail ? apiError(500, "internal", "database is locked") : HttpResponse.json(JELLYFIN_MOCKUP),
      ),
    );
    renderCard();

    expect(await screen.findByRole("alert")).toHaveTextContent("database is locked");
    fail = false;
    await user.click(screen.getByRole("button", { name: "Retry" }));
    expect(await screen.findByText("Not connected")).toBeInTheDocument();
  });
});
