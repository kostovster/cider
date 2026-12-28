import { useState } from "react";
import { describe, expect, it } from "vitest";
import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent, { type UserEvent } from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { Toaster } from "sonner";

import type { PlexSectionView, PlexSettingsView } from "@/lib/api";
import { createAppQueryClient } from "@/lib/queryClient";
import { RestartBanner, RestartWaitProvider } from "@/components/blocks/restart-banner";
import { stubDesktop } from "@/test/music";
import { PLEX_MOCKUP, PLEX_SECTIONS_MOCKUP } from "@/test/quality-servers";
import { holdRestart, server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { renderRestartingCard } from "@/test/restarting-card";
import { PlexCard, type PlexCardProps } from "@/routes/admin/settings/PlexCard";
import { apiError } from "@/test/fixtures";
import { GUARD_SENTENCE, serveHomeSwitch } from "@/test/home-network";

const UNSET: PlexSettingsView = {
  has_token: false,
  url: null,
  genres_and_covers: false,
  updated_at: null,
};
const REFUSED = "Plex did not accept this token. Sign in to Plex and copy a fresh token.";

type Body = Record<string, unknown>;

function serve({
  settings = PLEX_MOCKUP,
  verdict = { status: "healthy" },
  sections = () => HttpResponse.json(PLEX_SECTIONS_MOCKUP),
}: {
  settings?: PlexSettingsView;
  verdict?: { status: string; detail?: string };
  sections?: () => Response;
} = {}) {
  const probes: Body[] = [];
  const listings: Body[] = [];
  const puts: Body[] = [];
  server.use(
    http.get("/api/plex-settings", () => HttpResponse.json(settings)),
    http.post("/api/plex-settings/test", async ({ request }) => {
      probes.push((await request.json()) as Body);
      return HttpResponse.json(verdict);
    }),
    http.post("/api/plex-settings/sections", async ({ request }) => {
      listings.push((await request.json()) as Body);
      return sections();
    }),
    http.put("/api/plex-settings", async ({ request }) => {
      puts.push((await request.json()) as Body);
      return HttpResponse.json(settings);
    }),
  );
  return { probes, listings, puts };
}

function renderCard(props: PlexCardProps = {}) {
  return renderRestartingCard(<PlexCard {...props} />);
}

// A layout change across `lg` mounts the settings section again, restart wait and card alike.
function MountsAgain() {
  const [mount, setMount] = useState(0);
  return (
    <>
      <button type="button" onClick={() => setMount((n) => n + 1)}>
        Mount again
      </button>
      <RestartWaitProvider key={mount}>
        <RestartBanner />
        <PlexCard />
      </RestartWaitProvider>
      <Toaster />
    </>
  );
}

async function status(): Promise<HTMLElement> {
  return (await screen.findByText("Status")).parentElement as HTMLElement;
}

async function pick(user: UserEvent, field: string, option: string) {
  await user.click(screen.getByRole("combobox", { name: field }));
  await user.click(await screen.findByRole("option", { name: option }));
}

describe("PlexCard", () => {
  it("probes the saved server, reads Connected and fills each library from its list", async () => {
    stubDesktop();
    const calls = serve();
    renderCard();

    expect(await within(await status()).findByText("Connected")).toBeInTheDocument();
    expect(screen.getByRole("textbox", { name: "Server" })).toHaveValue("http://192.0.2.10:32400");
    expect(screen.getByText("Saved")).toBeInTheDocument();
    await waitFor(() =>
      expect(screen.getByRole("combobox", { name: "Movies" })).toHaveTextContent("Movies"),
    );
    expect(screen.getByRole("combobox", { name: "Series" })).toHaveTextContent("TV Shows");
    expect(screen.getByRole("combobox", { name: "Music" })).toHaveTextContent("Music");
    // The saved token is probed by leaving it out of the body.
    expect(calls.probes).toEqual([
      {
        url: "http://192.0.2.10:32400",
        movies_section: "1",
        series_section: "2",
        music_section: "3",
        genres_and_covers: false,
      },
    ]);
    expect(screen.queryByText("Unsaved changes")).toBeNull();
  });

  it("saves the switch for genres and covers with the form, asking nothing first", async () => {
    stubDesktop();
    const user = userEvent.setup();
    const calls = serve();
    renderCard();
    const toggle = await screen.findByRole("switch", { name: "Genres and sharper covers" });

    expect(toggle).not.toBeChecked();
    expect(toggle).toHaveAccessibleDescription(
      "Writes each album's genres into Plex, in place of Plex's own, and swaps covers under 500 pixels for sharper ones.",
    );
    await user.click(toggle);
    await user.click(screen.getByRole("button", { name: "Save and restart" }));

    await waitFor(() =>
      expect(calls.puts).toEqual([
        expect.objectContaining({ url: "http://192.0.2.10:32400", genres_and_covers: true }),
      ]),
    );
  });

  it("shows the switch as it is saved", async () => {
    serve({ settings: { ...PLEX_MOCKUP, genres_and_covers: true } });
    renderCard();

    expect(await screen.findByRole("switch", { name: "Genres and sharper covers" })).toBeChecked();
  });

  it("reads Not connected and probes nothing while no server is saved", async () => {
    const calls = serve({ settings: UNSET });
    renderCard();

    expect(await within(await status()).findByText("Not connected")).toBeInTheDocument();
    expect(screen.getByLabelText("Plex token")).toBeInTheDocument();
    expect(screen.getByRole("combobox", { name: "Movies" })).toBeDisabled();
    expect(screen.getByText("Test lists the server's libraries.")).toBeInTheDocument();
    expect(calls.probes).toEqual([]);
  });

  it("puts a failing server's reason under Status and lists no libraries", async () => {
    const calls = serve({ verdict: { status: "unhealthy", detail: REFUSED } });
    renderCard();

    expect(await within(await status()).findByText("Can't connect")).toBeInTheDocument();
    expect(screen.getByText(REFUSED)).toBeInTheDocument();
    expect(screen.getByRole("combobox", { name: "Movies" })).toHaveTextContent("Library 1");
    expect(calls.listings).toEqual([]);
  });

  it("Test probes the form as typed, then lists that server's libraries", async () => {
    stubDesktop();
    const user = userEvent.setup();
    const calls = serve();
    renderCard();
    const url = await screen.findByRole("textbox", { name: "Server" });
    await within(await status()).findByText("Connected");

    await user.clear(url);
    await user.type(url, "http://192.0.2.20:32400");
    await user.click(screen.getByRole("button", { name: "Test" }));

    await waitFor(() => expect(calls.listings).toHaveLength(2));
    expect(calls.probes[1]).toMatchObject({ url: "http://192.0.2.20:32400" });
    expect(calls.listings[1]).toMatchObject({ url: "http://192.0.2.20:32400" });
    expect(calls.puts).toEqual([]);
  });

  it("takes a new server's one library of each kind, and none where it has two", async () => {
    stubDesktop();
    const user = userEvent.setup();
    serve({
      settings: UNSET,
      sections: () =>
        HttpResponse.json([...PLEX_SECTIONS_MOCKUP, { key: "4", title: "Anime", kind: "series" }]),
    });
    renderCard();

    await user.type(await screen.findByLabelText("Server"), "http://192.0.2.10:32400");
    await user.click(screen.getByRole("button", { name: "Test" }));

    await waitFor(() =>
      expect(screen.getByRole("combobox", { name: "Movies" })).toHaveTextContent("Movies"),
    );
    expect(screen.getByRole("combobox", { name: "Music" })).toHaveTextContent("Music");
    expect(screen.getByRole("combobox", { name: "Series" })).toHaveTextContent("Don't refresh");
  });

  it("never changes a saved server's libraries on its Test", async () => {
    stubDesktop();
    const user = userEvent.setup();
    const calls = serve({ settings: { ...PLEX_MOCKUP, movies_section: null } });
    renderCard();
    await within(await status()).findByText("Connected");

    await user.click(screen.getByRole("button", { name: "Test" }));

    await waitFor(() => expect(calls.listings).toHaveLength(2));
    await within(await status()).findByText("Connected");
    expect(screen.getByRole("combobox", { name: "Movies" })).toHaveTextContent("Don't refresh");
    expect(screen.queryByText("Unsaved changes")).toBeNull();
  });

  it("says why the libraries could not be listed, under them", async () => {
    serve({
      sections: () => apiError(502, "bad_gateway", "Plex sent a library list cider could not read"),
    });
    renderCard();

    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Couldn't list the server's libraries: Plex sent a library list cider could not read",
    );
    expect(within(await status()).getByText("Connected")).toBeInTheDocument();
  });

  it("picks a library, saves the whole row without the untouched token, waits out the restart, then says cider is back", async () => {
    stubDesktop();
    const user = userEvent.setup();
    const calls = serve({
      settings: { ...PLEX_MOCKUP, music_section: null },
    });
    renderCard();
    await waitFor(() => expect(screen.getByRole("combobox", { name: "Music" })).toBeEnabled());

    await pick(user, "Music", "Music");
    expect(screen.getByText("Unsaved changes")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Save and restart" }));

    expect(await screen.findByText("cider is back")).toBeInTheDocument();
    expect(calls.puts).toEqual([
      {
        url: "http://192.0.2.10:32400",
        movies_section: "1",
        series_section: "2",
        music_section: "3",
        genres_and_covers: false,
      },
    ]);
    expect(screen.queryByText("Saved. Restarting cider…")).toBeNull();
  });

  it("probes the server just saved once cider is back, not the one it replaced", async () => {
    stubDesktop();
    const user = userEvent.setup();
    const NEW_URL = "http://192.0.2.99:32400";
    let stored: PlexSettingsView = { ...PLEX_MOCKUP };
    const probes: Body[] = [];
    server.use(
      http.get("/api/plex-settings", () => HttpResponse.json(stored)),
      http.post("/api/plex-settings/test", async ({ request }) => {
        const body = (await request.json()) as Body;
        probes.push(body);
        // Only the newly saved server answers; the old one is gone.
        return HttpResponse.json(
          body.url === NEW_URL ? { status: "healthy" } : { status: "unhealthy", detail: REFUSED },
        );
      }),
      http.post("/api/plex-settings/sections", () => HttpResponse.json(PLEX_SECTIONS_MOCKUP)),
      http.put("/api/plex-settings", async ({ request }) => {
        const body = (await request.json()) as { url: string };
        stored = { ...stored, url: body.url };
        return HttpResponse.json(stored);
      }),
    );
    renderCard();
    const url = await screen.findByRole("textbox", { name: "Server" });
    await waitFor(() => expect(probes).toHaveLength(1));

    await user.clear(url);
    await user.type(url, NEW_URL);
    await user.click(screen.getByRole("button", { name: "Replace" }));
    await user.type(screen.getByLabelText("Plex token"), "new-token");
    await user.click(screen.getByRole("button", { name: "Save and restart" }));
    await screen.findByText("cider is back");

    await waitFor(() => expect(probes.at(-1)).toMatchObject({ url: NEW_URL }));
    expect(await within(await status()).findByText("Connected")).toBeInTheDocument();
  });

  it("reads the server just saved after a restart, not an earlier Test of another server", async () => {
    stubDesktop();
    const user = userEvent.setup();
    const BAD = "http://192.0.2.66:32400";
    let stored: PlexSettingsView = { ...PLEX_MOCKUP };
    const probes: string[] = [];
    server.use(
      http.get("/api/plex-settings", () => HttpResponse.json(stored)),
      http.post("/api/plex-settings/test", async ({ request }) => {
        const body = (await request.json()) as { url: string };
        probes.push(body.url);
        return HttpResponse.json(
          body.url === PLEX_MOCKUP.url
            ? { status: "healthy" }
            : { status: "unhealthy", detail: "Plex is not reachable at this address." },
        );
      }),
      http.post("/api/plex-settings/sections", () => HttpResponse.json(PLEX_SECTIONS_MOCKUP)),
      http.put("/api/plex-settings", async ({ request }) => {
        const body = (await request.json()) as { url: string };
        stored = { ...stored, url: body.url };
        return HttpResponse.json(stored);
      }),
    );
    renderCard();
    const url = await screen.findByRole("textbox", { name: "Server" });
    await within(await status()).findByText("Connected");

    await user.click(screen.getByRole("button", { name: "Test" }));
    await waitFor(() => expect(probes).toHaveLength(2));
    await user.clear(url);
    await user.type(url, BAD);
    await user.click(screen.getByRole("button", { name: "Save and restart" }));
    await screen.findByText("cider is back");

    await waitFor(() => expect(probes.at(-1)).toBe(BAD));
    expect(await within(await status()).findByText("Can't connect")).toBeInTheDocument();
  });

  it("reads the token just saved after a restart, not an earlier Test of a mistyped token", async () => {
    stubDesktop();
    const user = userEvent.setup();
    let storedToken = "good-1";
    server.use(
      http.get("/api/plex-settings", () => HttpResponse.json(PLEX_MOCKUP)),
      http.post("/api/plex-settings/test", async ({ request }) => {
        const body = (await request.json()) as { token?: string };
        return HttpResponse.json(
          (body.token ?? storedToken) === "bad"
            ? { status: "unhealthy", detail: REFUSED }
            : { status: "healthy" },
        );
      }),
      http.post("/api/plex-settings/sections", () => HttpResponse.json(PLEX_SECTIONS_MOCKUP)),
      http.put("/api/plex-settings", async ({ request }) => {
        const body = (await request.json()) as { token?: string };
        if (typeof body.token === "string") storedToken = body.token;
        return HttpResponse.json(PLEX_MOCKUP);
      }),
    );
    renderCard();
    await within(await status()).findByText("Connected");

    await user.click(screen.getByRole("button", { name: "Replace" }));
    const token = screen.getByLabelText("Plex token");
    await user.type(token, "bad");
    await user.click(screen.getByRole("button", { name: "Test" }));
    await within(await status()).findByText("Can't connect");
    await user.clear(token);
    await user.type(token, "good-2");
    await user.click(screen.getByRole("button", { name: "Save and restart" }));
    await screen.findByText("cider is back");

    expect(storedToken).toBe("good-2");
    expect(await within(await status()).findByText("Connected")).toBeInTheDocument();
    expect(screen.queryByText(REFUSED)).toBeNull();
  });

  it("shows the libraries just saved after a restart the card mounted again during", async () => {
    stubDesktop();
    const user = userEvent.setup();
    let stored = UNSET;
    server.use(
      http.get("/api/plex-settings", () => HttpResponse.json(stored)),
      http.post("/api/plex-settings/test", () => HttpResponse.json({ status: "healthy" })),
      http.post("/api/plex-settings/sections", () => HttpResponse.json(PLEX_SECTIONS_MOCKUP)),
      http.put("/api/plex-settings", () => {
        stored = PLEX_MOCKUP;
        return HttpResponse.json(stored);
      }),
    );
    const restart = holdRestart();
    // The app's client: a card mounted again reads the cached row without fetching it.
    renderWithProviders(<MountsAgain />, ["/"], { queryClient: createAppQueryClient() });
    await user.type(
      await screen.findByRole("textbox", { name: "Server" }),
      "http://192.0.2.10:32400",
    );
    await user.type(screen.getByLabelText("Plex token"), "fresh-token");
    await user.click(screen.getByRole("button", { name: "Test" }));
    await waitFor(() => expect(screen.getByRole("combobox", { name: "Movies" })).toBeEnabled());
    await pick(user, "Movies", "Movies");
    await pick(user, "Series", "TV Shows");
    await pick(user, "Music", "Music");
    await user.click(screen.getByRole("button", { name: "Save and restart" }));
    await screen.findByText("Saved. Restarting cider…");

    await user.click(screen.getByRole("button", { name: "Mount again" }));
    await waitFor(() =>
      expect(screen.getByRole("combobox", { name: "Movies" })).toHaveTextContent("Don't refresh"),
    );
    restart.back();
    await screen.findByText("cider is back");

    await waitFor(() =>
      expect(screen.getByRole("combobox", { name: "Movies" })).toHaveTextContent("Movies"),
    );
    expect(screen.getByRole("combobox", { name: "Series" })).toHaveTextContent("TV Shows");
    expect(screen.getByRole("combobox", { name: "Music" })).toHaveTextContent("Music");
    expect(screen.queryByText("Unsaved changes")).toBeNull();
  });

  it("drops a Test still running when Discard is pressed", async () => {
    stubDesktop();
    const user = userEvent.setup();
    let release: () => void = () => {};
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    let probes = 0;
    server.use(
      http.get("/api/plex-settings", () => HttpResponse.json(PLEX_MOCKUP)),
      http.post("/api/plex-settings/test", async () => {
        probes += 1;
        if (probes > 1) await gate;
        return HttpResponse.json(
          probes > 1 ? { status: "unhealthy", detail: REFUSED } : { status: "healthy" },
        );
      }),
      http.post("/api/plex-settings/sections", () => HttpResponse.json(PLEX_SECTIONS_MOCKUP)),
    );
    renderCard();
    const url = await screen.findByRole("textbox", { name: "Server" });
    await within(await status()).findByText("Connected");

    await user.type(url, "0");
    await user.click(screen.getByRole("button", { name: "Test" }));
    await screen.findByRole("button", { name: "Testing…" });
    await user.click(screen.getByRole("button", { name: "Discard" }));
    await within(await status()).findByText("Connected");
    const lateAnswer = new Promise<void>((resolve) => {
      const answered = ({ request }: { request: Request }) => {
        if (new URL(request.url).pathname === "/api/plex-settings/test") {
          server.events.removeListener("response:mocked", answered);
          resolve();
        }
      };
      server.events.on("response:mocked", answered);
    });
    await act(async () => {
      release();
      await lateAnswer;
    });
    await act(async () => {});

    expect(probes).toBe(2);
    expect(within(await status()).queryByText("Can't connect")).toBeNull();
    expect(within(await status()).getByText("Connected")).toBeInTheDocument();
  });

  it("drops a Test's verdict on Discard, back to the saved server's", async () => {
    stubDesktop();
    const user = userEvent.setup();
    const calls = serve();
    renderCard();
    const url = await screen.findByRole("textbox", { name: "Server" });
    await within(await status()).findByText("Connected");
    server.use(
      http.post("/api/plex-settings/test", () =>
        HttpResponse.json({ status: "unhealthy", detail: REFUSED }),
      ),
    );

    await user.type(url, "0");
    await user.click(screen.getByRole("button", { name: "Test" }));
    await within(await status()).findByText("Can't connect");
    await user.click(screen.getByRole("button", { name: "Discard" }));

    expect(await within(await status()).findByText("Connected")).toBeInTheDocument();
    expect(screen.queryByText(REFUSED)).toBeNull();
    expect(calls.puts).toEqual([]);
  });

  it("shows a refused save in the save bar and keeps the edit", async () => {
    stubDesktop();
    const user = userEvent.setup();
    serve();
    server.use(http.put("/api/plex-settings", () => apiError(400, "bad_request", REFUSED)));
    renderCard();
    const url = await screen.findByRole("textbox", { name: "Server" });

    await user.type(url, "/x");
    await user.click(screen.getByRole("button", { name: "Save and restart" }));

    expect(await screen.findByRole("alert")).toHaveTextContent(REFUSED);
    expect(url).toHaveValue("http://192.0.2.10:32400/x");
    expect(screen.queryByText("cider is back")).toBeNull();
  });

  it("Replace opens the token field, and Remove the saved token sends null", async () => {
    stubDesktop();
    const user = userEvent.setup();
    const calls = serve();
    renderCard();

    await user.click(await screen.findByRole("button", { name: "Replace" }));
    await user.click(screen.getByRole("checkbox", { name: "Clear Plex token" }));
    await user.click(screen.getByRole("button", { name: "Save and restart" }));

    await screen.findByText("cider is back");
    expect(calls.puts[0]).toMatchObject({ token: null });
  });

  it("sends a typed token and nothing for a blank one", async () => {
    const user = userEvent.setup();
    const calls = serve({ settings: { ...UNSET, url: "http://192.0.2.10:32400" } });
    renderCard();

    await user.type(await screen.findByLabelText("Plex token"), "fresh-token");
    await user.click(screen.getByRole("button", { name: "Save and restart" }));

    await screen.findByText("cider is back");
    expect(calls.puts[0]).toMatchObject({ token: "fresh-token" });
  });

  it("shows the save bar only while dirty, and Discard puts the saved values back", async () => {
    const user = userEvent.setup();
    serve();
    renderCard();
    const url = await screen.findByRole("textbox", { name: "Server" });

    expect(screen.queryByRole("button", { name: "Discard" })).toBeNull();
    await user.type(url, "/x");
    await user.click(screen.getByRole("button", { name: "Discard" }));

    expect(url).toHaveValue("http://192.0.2.10:32400");
    expect(screen.queryByText("Unsaved changes")).toBeNull();
  });

  it("names a saved library the server no longer lists", async () => {
    serve({ settings: { ...PLEX_MOCKUP, movies_section: "9" } });
    renderCard();

    await waitFor(() =>
      expect(screen.getByRole("combobox", { name: "Movies" })).toHaveTextContent(
        "Library 9, not on this server",
      ),
    );
  });

  it("names an untitled library by its id", async () => {
    const untitled: PlexSectionView[] = [{ key: "1", title: "", kind: "movies" }];
    serve({ sections: () => HttpResponse.json(untitled) });
    renderCard();

    await waitFor(() =>
      expect(screen.getByRole("combobox", { name: "Movies" })).toHaveTextContent("Library 1"),
    );
  });

  it("registers its edits under plex.plex-server, and the wizard's copy under its own id", async () => {
    const user = userEvent.setup();
    serve();
    renderCard({ guardId: "wizard.plex-server" });

    await user.type(await screen.findByRole("textbox", { name: "Server" }), "/x");

    await waitFor(() =>
      expect(screen.getByRole("status", { name: "Dirty sources" })).toHaveTextContent(
        /^wizard\.plex-server$/,
      ),
    );
  });

  it("registers under plex.plex-server by default", async () => {
    const user = userEvent.setup();
    serve();
    renderCard();

    await user.type(await screen.findByRole("textbox", { name: "Server" }), "/x");

    await waitFor(() =>
      expect(screen.getByRole("status", { name: "Dirty sources" })).toHaveTextContent(
        /^plex\.plex-server$/,
      ),
    );
  });

  it("a Test refused for the home network asks for it, and tests again once it is allowed", async () => {
    stubDesktop();
    const user = userEvent.setup();
    serve({ settings: UNSET });
    const home = serveHomeSwitch();
    server.use(
      http.post("/api/plex-settings/test", () =>
        home.answer(() => HttpResponse.json({ status: "healthy" })),
      ),
    );
    renderCard();

    await user.type(
      await screen.findByRole("textbox", { name: "Server" }),
      "http://192.168.1.20:32400",
    );
    await user.click(screen.getByRole("button", { name: "Test" }));

    expect(await screen.findByText(/is on your home network\./)).toHaveTextContent(
      "192.168.1.20 is on your home network. cider may not reach it yet.",
    );
    expect(screen.queryByText(GUARD_SENTENCE)).toBeNull();

    await user.click(screen.getByRole("button", { name: "Allow home network" }));

    expect(await within(await status()).findByText("Connected")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Allow home network" })).toBeNull();
  });

  it("a save refused for the home network is saved once it is allowed", async () => {
    stubDesktop();
    const user = userEvent.setup();
    const calls = serve({ settings: UNSET });
    const home = serveHomeSwitch();
    server.use(
      http.put("/api/plex-settings", async ({ request }) => {
        const body = (await request.json()) as Body;
        return home.answer(() => {
          calls.puts.push(body);
          return HttpResponse.json(PLEX_MOCKUP);
        });
      }),
    );
    renderCard();

    await user.type(
      await screen.findByRole("textbox", { name: "Server" }),
      "http://192.168.1.20:32400",
    );
    await user.click(screen.getByRole("button", { name: "Save and restart" }));
    await user.click(await screen.findByRole("button", { name: "Allow home network" }));

    expect(await screen.findByText("cider is back")).toBeInTheDocument();
    expect(calls.puts).toHaveLength(1);
    expect(calls.puts[0]).toMatchObject({ url: "http://192.168.1.20:32400" });
    expect(screen.queryByRole("button", { name: "Allow home network" })).toBeNull();
  });

  it("says a failed load failed, and Retry loads the form", async () => {
    const user = userEvent.setup();
    let fail = true;
    serve();
    server.use(
      http.get("/api/plex-settings", () =>
        fail ? apiError(500, "internal", "database is locked") : HttpResponse.json(PLEX_MOCKUP),
      ),
    );
    renderCard();

    expect(await screen.findByRole("alert")).toHaveTextContent("database is locked");
    fail = false;
    await user.click(screen.getByRole("button", { name: "Retry" }));
    expect(await screen.findByRole("textbox", { name: "Server" })).toBeInTheDocument();
  });
});
