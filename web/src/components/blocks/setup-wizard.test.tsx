import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";

import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { makeJellyfinSettings, makeSetupStatus } from "@/test/fixtures";
import { SetupWizardGate } from "@/components/blocks/setup-wizard";
import { classesOf, expectText, surfaceOf } from "@/test/contrast";
import { DownloadClientEditor } from "@/components/blocks/download-client-editor";
import { IndexerEditor } from "@/components/blocks/indexer-editor";
import { RestartWaitProvider } from "@/components/blocks/restart-banner";
import { MetadataCard } from "@/routes/admin/settings/MetadataCard";
import { PlexCard } from "@/routes/admin/settings/PlexCard";
import { JellyfinCard } from "@/routes/admin/settings/JellyfinCard";
import { AddRootFolderDialog } from "@/routes/admin/settings/groups/RootFoldersGroup";
import { useUiStore } from "@/store";
import type { ScanStatusView } from "@/lib/api";

const IDLE_SCAN = {
  state: "idle",
  total_seen: 0,
  confident: 0,
  needs_review: 0,
  no_match: 0,
  started_at: null,
  finished_at: null,
  error: null,
  updated_at: null,
  deferred: 0,
  waiting_on: null,
  roots: [],
} satisfies ScanStatusView;

// Every wizard renders the scan step, which reads the scan status.
beforeEach(() => {
  server.use(http.get("/api/library/scan", () => HttpResponse.json(IDLE_SCAN)));
});

// The discard prompt Radix opens on Escape finishes mounting after user-event's
// act() scope ends, so the key goes through fireEvent inside an async act().
async function pressEscape(): Promise<void> {
  await act(async () => {
    fireEvent.keyDown(document.activeElement ?? document.body, { key: "Escape" });
  });
}

function renderWizard() {
  return renderWithProviders(
    <SetupWizardGate>
      <div>home content</div>
    </SetupWizardGate>,
    ["/admin"],
  );
}

describe("SetupWizardGate", () => {
  beforeEach(() => {
    useUiStore.setState({ addTitleModal: null });
  });
  afterEach(() => {
    useUiStore.setState({ addTitleModal: null });
  });

  it("renders every prerequisite step from the setup status", async () => {
    server.use(http.get("/api/setup/status", () => HttpResponse.json(makeSetupStatus())));
    renderWizard();

    expect(await screen.findByText("Welcome to cider")).toBeInTheDocument();
    expect(screen.getByText("Add a root folder")).toBeInTheDocument();
    expect(screen.getByText("Connect a download client")).toBeInTheDocument();
    expect(screen.getByText("Add an indexer")).toBeInTheDocument();
    expect(screen.getByText("Add your first title")).toBeInTheDocument();
    // The wizard takes over the route — the home content is not rendered.
    expect(screen.queryByText("home content")).toBeNull();
  });

  it("names all four download clients in the download-client step", async () => {
    server.use(http.get("/api/setup/status", () => HttpResponse.json(makeSetupStatus())));
    renderWizard();

    const step = (await screen.findByText("Connect a download client")).closest(
      "li",
    ) as HTMLElement;
    expect(
      within(step).getByText(
        "Add qBittorrent, SABnzbd, NZBGet or slskd so cider can fetch releases.",
      ),
    ).toBeInTheDocument();
  });

  it("marks a satisfied prerequisite's step done from its flag", async () => {
    server.use(
      http.get("/api/setup/status", () =>
        HttpResponse.json(makeSetupStatus({ has_root_folder: true })),
      ),
    );
    renderWizard();

    const step = (await screen.findByText("Add a root folder")).closest("li") as HTMLElement;
    expect(within(step).getByText("Done")).toBeInTheDocument();
    expect(within(step).getByLabelText("completed")).toBeInTheDocument();

    const pending = screen.getByText("Add an indexer").closest("li") as HTMLElement;
    expect(within(pending).queryByText("Done")).not.toBeInTheDocument();
  });

  it("keeps every step CTA operable regardless of prior-step state", async () => {
    server.use(http.get("/api/setup/status", () => HttpResponse.json(makeSetupStatus())));
    renderWizard();

    await screen.findByText("Welcome to cider");
    // Non-blocking: a later step never disables its CTA even while earlier
    // prerequisites are pending.
    expect(screen.getByRole("button", { name: "Add download client" })).toBeEnabled();
    expect(screen.getByRole("button", { name: "Add indexer" })).toBeEnabled();
  });

  it("opens the reused root-folder editor from its step CTA", async () => {
    const user = userEvent.setup();
    server.use(
      http.get("/api/setup/status", () => HttpResponse.json(makeSetupStatus())),
      http.get("/api/fs/browse", () => HttpResponse.json([])),
    );
    renderWizard();

    await user.click(await screen.findByRole("button", { name: "Add root folder" }));
    expect(await screen.findByRole("dialog", { name: "Add root folder" })).toBeInTheDocument();
  });

  it("opens the shared Add Title modal via the store, not a URL", async () => {
    const user = userEvent.setup();
    server.use(http.get("/api/setup/status", () => HttpResponse.json(makeSetupStatus())));
    renderWizard();

    await user.click(await screen.findByRole("button", { name: /add a movie/i }));
    expect(useUiStore.getState().addTitleModal).toEqual({
      step: "search",
      kind: "movie",
      query: "",
    });
  });

  it("latches completion and closes the wizard on Finish", async () => {
    const user = userEvent.setup();
    let puts = 0;
    server.use(
      http.get("/api/setup/status", () =>
        HttpResponse.json(
          makeSetupStatus({
            has_root_folder: true,
            has_download_client: true,
            has_indexer: true,
            has_titles: true,
          }),
        ),
      ),
      http.put("/api/setup/status", () => {
        puts += 1;
        return HttpResponse.json(
          makeSetupStatus({
            has_root_folder: true,
            has_download_client: true,
            has_indexer: true,
            has_titles: true,
            completed_at: 1_700_000_000,
          }),
        );
      }),
    );
    renderWizard();

    await user.click(await screen.findByRole("button", { name: "Finish setup" }));

    expect(await screen.findByText("home content")).toBeInTheDocument();
    expect(screen.queryByText("Welcome to cider")).toBeNull();
    await waitFor(() => expect(puts).toBe(1));
  });

  it("latches completion and closes the wizard on explicit dismiss", async () => {
    const user = userEvent.setup();
    let puts = 0;
    server.use(
      http.get("/api/setup/status", () => HttpResponse.json(makeSetupStatus())),
      http.put("/api/setup/status", () => {
        puts += 1;
        return HttpResponse.json(makeSetupStatus({ completed_at: 1_700_000_000 }));
      }),
    );
    renderWizard();

    await user.click(await screen.findByRole("button", { name: "Skip for now" }));

    expect(await screen.findByText("home content")).toBeInTheDocument();
    expect(screen.queryByText("Welcome to cider")).toBeNull();
    await waitFor(() => expect(puts).toBe(1));
  });

  it("does not render once completion is latched", async () => {
    server.use(
      http.get("/api/setup/status", () =>
        HttpResponse.json(makeSetupStatus({ completed_at: 1_700_000_000 })),
      ),
    );
    renderWizard();

    expect(await screen.findByText("home content")).toBeInTheDocument();
    expect(screen.queryByText("Welcome to cider")).toBeNull();
  });

  it("does not render for a non-admin / pre-bootstrap state (status route denied)", async () => {
    server.use(http.get("/api/setup/status", () => new HttpResponse(null, { status: 403 })));
    renderWizard();

    expect(await screen.findByText("home content")).toBeInTheDocument();
    expect(screen.queryByText("Welcome to cider")).toBeNull();
  });
});

const METADATA_SETTINGS = {
  has_tmdb_api_key: false,
  musicbrainz_user_agent: "cider/1.0",
  tmdb_region: "US",
  updated_at: 1_700_000_000,
};

const PLEX_SETTINGS = {
  has_token: false,
  url: null,
  movies_section: null,
  series_section: null,
  music_section: null,
  updated_at: 1_700_000_000,
};

describe("SetupWizardGate — connect step", () => {
  beforeEach(() => {
    server.use(
      http.get("/api/metadata-settings", () => HttpResponse.json(METADATA_SETTINGS)),
      http.get("/api/plex-settings", () => HttpResponse.json(PLEX_SETTINGS)),
      http.get("/api/jellyfin-settings", () => HttpResponse.json(makeJellyfinSettings())),
      http.post("/api/metadata-settings/test", () => HttpResponse.json({ status: "healthy" })),
      http.post("/api/jellyfin-settings/test", () => HttpResponse.json({ status: "healthy" })),
    );
  });

  it("renders the metadata-provider step before the first-title step (its search prerequisite)", async () => {
    server.use(http.get("/api/setup/status", () => HttpResponse.json(makeSetupStatus())));
    renderWizard();

    await screen.findByText("Welcome to cider");
    const steps = screen.getAllByRole("listitem");
    expect(steps).toHaveLength(6);
    const metadataIndex = steps.findIndex((step) =>
      within(step as HTMLElement).queryByText("Connect metadata providers"),
    );
    const titleIndex = steps.findIndex((step) =>
      within(step as HTMLElement).queryByText("Add your first title"),
    );
    expect(metadataIndex).toBeGreaterThanOrEqual(0);
    expect(metadataIndex).toBeLessThan(titleIndex);
    expect(
      within(steps[metadataIndex] as HTMLElement).getByText(
        /or a MusicBrainz contact email \(under Advanced\) for music\./,
      ),
    ).toBeInTheDocument();
  });

  it("marks the connect step done from the has_metadata_provider flag", async () => {
    server.use(
      http.get("/api/setup/status", () =>
        HttpResponse.json(makeSetupStatus({ has_metadata_provider: true })),
      ),
    );
    renderWizard();

    const step = (await screen.findByText("Connect metadata providers")).closest(
      "li",
    ) as HTMLElement;
    expect(within(step).getByText("Done")).toBeInTheDocument();
  });

  it("opens a dialog reusing the Metadata + Plex cards with their Test probes", async () => {
    const user = userEvent.setup();
    server.use(http.get("/api/setup/status", () => HttpResponse.json(makeSetupStatus())));
    renderWizard();

    await user.click(await screen.findByRole("button", { name: "Connect providers" }));
    const dialog = await screen.findByRole("dialog", { name: "Connect providers" });
    for (const name of ["Metadata", "Plex", "Jellyfin"]) {
      expect(await within(dialog).findByRole("region", { name })).toBeInTheDocument();
    }
    // The reused cards bring their live /test probes.
    expect(within(dialog).getByRole("button", { name: "Test" })).toBeInTheDocument();
    await user.click(within(dialog).getByRole("button", { name: /^TMDB/ }));
    expect(within(dialog).getByRole("button", { name: "Test TMDB" })).toBeInTheDocument();
  });

  it("flips the connect step done on a saved metadata key alone — Plex left untouched (optional)", async () => {
    const user = userEvent.setup();
    let hasMetadata = false;
    let plexPuts = 0;
    server.use(
      http.get("/api/setup/status", () =>
        HttpResponse.json(makeSetupStatus({ has_metadata_provider: hasMetadata })),
      ),
      http.put("/api/metadata-settings", async ({ request }) => {
        await request.json();
        hasMetadata = true;
        return HttpResponse.json(METADATA_SETTINGS);
      }),
      http.put("/api/plex-settings", () => {
        plexPuts += 1;
        return HttpResponse.json(PLEX_SETTINGS);
      }),
    );
    renderWizard();

    const step = (await screen.findByText("Connect metadata providers")).closest(
      "li",
    ) as HTMLElement;
    expect(within(step).queryByText("Done")).not.toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Connect providers" }));

    await user.click(await screen.findByRole("button", { name: /^TMDB/ }));
    const tmdb = await screen.findByLabelText("TMDB API key");
    await user.type(tmdb, "fresh-tmdb-key");
    const metadataForm = tmdb.closest("form") as HTMLElement;
    await user.click(within(metadataForm).getByRole("button", { name: "Save and restart" }));

    await waitFor(() => expect(within(step).getByText("Done")).toBeInTheDocument());
    expect(plexPuts).toBe(0);
  });

  it("asks before Esc drops unsaved provider edits, and closes once they are discarded", async () => {
    const user = userEvent.setup();
    server.use(http.get("/api/setup/status", () => HttpResponse.json(makeSetupStatus())));
    renderWizard();

    await user.click(await screen.findByRole("button", { name: "Connect providers" }));
    await user.type(await screen.findByLabelText("Plex token"), "typed-token");
    await pressEscape();

    await user.click(await screen.findByRole("button", { name: "Keep editing" }));
    expect(screen.getByLabelText("Plex token")).toHaveValue("typed-token");

    await pressEscape();
    await user.click(await screen.findByRole("button", { name: "Discard" }));
    await waitFor(() =>
      expect(screen.queryByRole("dialog", { name: "Connect providers" })).not.toBeInTheDocument(),
    );
  });

  it("holds the dialog open through Esc while a provider save is in flight", async () => {
    const user = userEvent.setup();
    let release: () => void = () => {};
    const saved = new Promise<void>((resolve) => {
      release = resolve;
    });
    server.use(
      http.get("/api/setup/status", () => HttpResponse.json(makeSetupStatus())),
      http.put("/api/metadata-settings", async () => {
        await saved;
        return HttpResponse.json(METADATA_SETTINGS);
      }),
    );
    renderWizard();

    await user.click(await screen.findByRole("button", { name: "Connect providers" }));
    const dialog = await screen.findByRole("dialog", { name: "Connect providers" });
    await user.click(await within(dialog).findByRole("button", { name: /^TMDB/ }));
    const tmdb = await within(dialog).findByLabelText("TMDB API key");
    await user.type(tmdb, "fresh-tmdb-key");
    const metadataForm = tmdb.closest("form") as HTMLElement;
    await user.click(within(metadataForm).getByRole("button", { name: "Save and restart" }));
    await within(metadataForm).findByText("Saving…");

    await pressEscape();

    expect(screen.queryByRole("dialog", { name: "Discard changes?" })).not.toBeInTheDocument();
    expect(dialog).toBeInTheDocument();

    release();
    await screen.findByText("Saved. Restarting cider…");
    await waitFor(() => expect(screen.queryByText("Saved. Restarting cider…")).toBeNull());
    await user.keyboard("{Escape}");
    await waitFor(() =>
      expect(screen.queryByRole("dialog", { name: "Connect providers" })).not.toBeInTheDocument(),
    );
  });

  it("holds the dialog open through Esc while a Plex save is in flight", async () => {
    const user = userEvent.setup();
    let release: () => void = () => {};
    const saved = new Promise<void>((resolve) => {
      release = resolve;
    });
    server.use(
      http.get("/api/setup/status", () => HttpResponse.json(makeSetupStatus())),
      http.put("/api/plex-settings", async () => {
        await saved;
        return HttpResponse.json({ ...PLEX_SETTINGS, has_token: true });
      }),
    );
    renderWizard();

    await user.click(await screen.findByRole("button", { name: "Connect providers" }));
    const dialog = await screen.findByRole("dialog", { name: "Connect providers" });
    const token = await within(dialog).findByLabelText("Plex token");
    await user.type(token, "fresh-plex-token");
    const plexForm = token.closest("form") as HTMLElement;
    await user.click(within(plexForm).getByRole("button", { name: "Save and restart" }));
    await within(plexForm).findByText("Saving…");

    await pressEscape();

    expect(screen.queryByRole("dialog", { name: "Discard changes?" })).not.toBeInTheDocument();
    expect(dialog).toBeInTheDocument();

    release();
    await screen.findByText("Saved. Restarting cider…");
    await waitFor(() => expect(screen.queryByText("Saved. Restarting cider…")).toBeNull());
    await user.keyboard("{Escape}");
    await waitFor(() =>
      expect(screen.queryByRole("dialog", { name: "Connect providers" })).not.toBeInTheDocument(),
    );
  });

  it("locks the other provider cards while a save restarts cider", async () => {
    const user = userEvent.setup();
    let back = false;
    let polls = 0;
    server.use(
      http.get("/api/setup/status", () => HttpResponse.json(makeSetupStatus())),
      http.put("/api/plex-settings", () =>
        HttpResponse.json({ ...PLEX_SETTINGS, has_token: true }),
      ),
      http.get("/ready", () => {
        polls += 1;
        if (polls === 1) return HttpResponse.json({ status: "ready", boot_id: "before" });
        return back
          ? HttpResponse.json({ status: "ready", boot_id: "after" })
          : new HttpResponse(null, { status: 502 });
      }),
    );
    renderWizard();

    await user.click(await screen.findByRole("button", { name: "Connect providers" }));
    const dialog = await screen.findByRole("dialog", { name: "Connect providers" });
    const token = await within(dialog).findByLabelText("Plex token");
    await user.type(token, "fresh-plex-token");
    const plexForm = token.closest("form") as HTMLElement;
    const metadata = within(dialog).getByRole("region", { name: "Metadata" });
    await user.click(within(plexForm).getByRole("button", { name: "Save and restart" }));
    await screen.findByText("Saved. Restarting cider…");

    expect(metadata.closest("[inert]")).not.toBeNull();

    back = true;
    await waitFor(() => expect(screen.queryByText("Saved. Restarting cider…")).toBeNull());
    expect(metadata.closest("[inert]")).toBeNull();
  });

  it("closes on Esc at once while the provider cards are clean", async () => {
    const user = userEvent.setup();
    server.use(http.get("/api/setup/status", () => HttpResponse.json(makeSetupStatus())));
    renderWizard();

    await user.click(await screen.findByRole("button", { name: "Connect providers" }));
    await screen.findByLabelText("Plex token");
    await user.keyboard("{Escape}");

    await waitFor(() =>
      expect(screen.queryByRole("dialog", { name: "Connect providers" })).not.toBeInTheDocument(),
    );
    expect(screen.queryByText("Discard changes?")).not.toBeInTheDocument();
  });

  it("mounts beside the settings page's cards and editors without claiming their guard ids", async () => {
    const user = userEvent.setup();
    server.use(http.get("/api/setup/status", () => HttpResponse.json(makeSetupStatus())));
    renderWithProviders(
      <>
        <SetupWizardGate>
          <div>home content</div>
        </SetupWizardGate>
        <RestartWaitProvider>
          <MetadataCard />
          <PlexCard />
          <JellyfinCard />
        </RestartWaitProvider>
        <IndexerEditor
          open={false}
          onOpenChange={() => {}}
          onSaved={() => {}}
          guardId="sources.indexers"
        />
        <DownloadClientEditor
          open={false}
          onOpenChange={() => {}}
          onSaved={() => {}}
          guardId="downloading.download-clients"
        />
        <AddRootFolderDialog open={false} onOpenChange={() => {}} onAdded={() => {}} />
      </>,
      ["/admin"],
    );

    await user.click(await screen.findByRole("button", { name: "Connect providers" }));
    const dialog = await screen.findByRole("dialog", { name: "Connect providers" });
    expect(await within(dialog).findByRole("region", { name: "Plex" })).toBeInTheDocument();
  });

  it("the connect dialog shows the Plex and Jellyfin cards", async () => {
    const user = userEvent.setup();
    server.use(http.get("/api/setup/status", () => HttpResponse.json(makeSetupStatus())));
    renderWizard();

    const step = (await screen.findByText("Connect metadata providers")).closest(
      "li",
    ) as HTMLElement;
    expect(within(step).getByText(/Plex or Jellyfin is optional\./)).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Connect providers" }));
    const dialog = await screen.findByRole("dialog", { name: "Connect providers" });
    expect(within(dialog).getByText(/Plex or Jellyfin is optional\./)).toBeInTheDocument();
    const plex = await within(dialog).findByRole("region", { name: "Plex" });
    const jellyfin = await within(dialog).findByRole("region", { name: "Jellyfin" });
    expect(plex.compareDocumentPosition(jellyfin) & Node.DOCUMENT_POSITION_FOLLOWING).toBe(
      Node.DOCUMENT_POSITION_FOLLOWING,
    );
    await user.click(within(dialog).getByRole("button", { name: /^Jellyfin/ }));
    expect(await within(dialog).findByLabelText("Jellyfin API key")).toBeInTheDocument();
  });

  it("the dialog stays open while a Jellyfin save is in flight", async () => {
    const user = userEvent.setup();
    let release: () => void = () => {};
    const saved = new Promise<void>((resolve) => {
      release = resolve;
    });
    server.use(
      http.get("/api/setup/status", () => HttpResponse.json(makeSetupStatus())),
      http.put("/api/jellyfin-settings", async () => {
        await saved;
        return HttpResponse.json(makeJellyfinSettings({ has_api_key: true }));
      }),
    );
    renderWizard();

    await user.click(await screen.findByRole("button", { name: "Connect providers" }));
    const dialog = await screen.findByRole("dialog", { name: "Connect providers" });
    await user.click(await within(dialog).findByRole("button", { name: /^Jellyfin/ }));
    const apiKey = await within(dialog).findByLabelText("Jellyfin API key");
    await user.type(apiKey, "fresh-jellyfin-key");
    const jellyfinForm = apiKey.closest("form") as HTMLElement;
    await user.click(within(jellyfinForm).getByRole("button", { name: "Save and restart" }));
    await within(jellyfinForm).findByText("Saving…");

    await pressEscape();

    expect(screen.queryByRole("dialog", { name: "Discard changes?" })).not.toBeInTheDocument();
    expect(dialog).toBeInTheDocument();

    release();
    await screen.findByText("Saved. Restarting cider…");
    await waitFor(() => expect(screen.queryByText("Saved. Restarting cider…")).toBeNull());
    await user.keyboard("{Escape}");
    await waitFor(() =>
      expect(screen.queryByRole("dialog", { name: "Connect providers" })).not.toBeInTheDocument(),
    );
  });

  it("closing with a dirty Jellyfin form prompts to discard", async () => {
    const user = userEvent.setup();
    server.use(http.get("/api/setup/status", () => HttpResponse.json(makeSetupStatus())));
    renderWizard();

    await user.click(await screen.findByRole("button", { name: "Connect providers" }));
    await user.click(await screen.findByRole("button", { name: /^Jellyfin/ }));
    await user.type(await screen.findByLabelText("Jellyfin API key"), "typed-key");
    await pressEscape();

    await user.click(await screen.findByRole("button", { name: "Keep editing" }));
    expect(screen.getByLabelText("Jellyfin API key")).toHaveValue("typed-key");

    await pressEscape();
    await user.click(await screen.findByRole("button", { name: "Discard" }));
    await waitFor(() =>
      expect(screen.queryByRole("dialog", { name: "Connect providers" })).not.toBeInTheDocument(),
    );
  });

  it("saving Jellyfin does not complete the metadata step", async () => {
    const user = userEvent.setup();
    let statusReads = 0;
    server.use(
      http.get("/api/setup/status", () => {
        statusReads += 1;
        return HttpResponse.json(makeSetupStatus());
      }),
      http.put("/api/jellyfin-settings", () =>
        HttpResponse.json(
          makeJellyfinSettings({ url: "http://192.168.1.10:8096", has_api_key: true }),
        ),
      ),
    );
    renderWizard();

    const step = (await screen.findByText("Connect metadata providers")).closest(
      "li",
    ) as HTMLElement;
    await user.click(screen.getByRole("button", { name: "Connect providers" }));
    await user.click(await screen.findByRole("button", { name: /^Jellyfin/ }));
    const apiKey = await screen.findByLabelText("Jellyfin API key");
    await user.type(apiKey, "fresh-jellyfin-key");
    const jellyfinForm = apiKey.closest("form") as HTMLElement;
    const readsBeforeSave = statusReads;
    await user.click(within(jellyfinForm).getByRole("button", { name: "Save and restart" }));
    await waitFor(() => expect(within(jellyfinForm).queryByText("Unsaved changes")).toBeNull());

    // The save re-reads the setup status; done-ness stays has_metadata_provider.
    await waitFor(() => expect(statusReads).toBeGreaterThan(readsBeforeSave));
    expect(within(step).queryByText("Done")).not.toBeInTheDocument();
  });
});

describe("SetupWizardGate palette A contrast", () => {
  it("keeps a pending step's number at AA on its tint", async () => {
    server.use(http.get("/api/setup/status", () => HttpResponse.json(makeSetupStatus())));
    renderWizard();
    const step = (await screen.findByText("Add a root folder")).closest("li");
    const badge = step?.querySelector("span[aria-hidden]")?.parentElement;
    expectText("pending step number", classesOf(badge), surfaceOf(badge));
  });
});
