import { beforeEach, describe, expect, it } from "vitest";
import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";

import { queryKeys } from "@/lib/queryKeys";
import { server } from "@/test/server";
import { renderWithProviders, testQueryClient } from "@/test/render";
import {
  EMPTY_ROOT_FOLDER,
  makeHomeView,
  makeJellyfinSettings,
  makeScanIdle,
  makeSetupStatus,
} from "@/test/fixtures";
import { makeLibraryScanRunning } from "@/test/library";
import { classesOf, expectText, surfaceOf } from "@/test/contrast";
import { DownloadClientEditor } from "@/components/blocks/download-client-editor";
import { IndexerEditor } from "@/components/blocks/indexer-editor";
import { RestartWaitProvider } from "@/components/blocks/restart-banner";
import { MetadataCard } from "@/routes/admin/settings/MetadataCard";
import { PlexCard } from "@/routes/admin/settings/PlexCard";
import { JellyfinCard } from "@/routes/admin/settings/JellyfinCard";
import { AddRootFolderDialog } from "@/routes/admin/settings/root-folders/AddRootFolderDialog";
import { SetupWizardGate } from "@/routes/admin/setup/setup-wizard-gate";
import type {
  DownloadClientView,
  RootFolderView,
  ScanStatusView,
  SetupStatusView,
} from "@/lib/api";

const NEVER_SCANNED: ScanStatusView = {
  ...makeScanIdle(),
  state: "idle",
  total_seen: 0,
  confident: 0,
  needs_review: 0,
  started_at: null,
  finished_at: null,
};

const SCANNED: ScanStatusView = {
  ...makeScanIdle(),
  started_at: 1_700_000_000,
  finished_at: 1_700_000_500,
};

const WITHOUT_SCAN: Partial<SetupStatusView> = {
  has_root_folder: true,
  has_download_client: true,
  has_indexer: true,
  has_tmdb_key: true,
};

const MOVIES: RootFolderView = {
  ...EMPTY_ROOT_FOLDER,
  id: 1,
  media_type: "movies",
  path: "/media/movies",
  created_at: 1_700_000_000,
};

const CLIENT: DownloadClientView = {
  auth_kind: "subnet",
  created_at: 1_700_000_000,
  enabled: true,
  has_password: false,
  id: 1,
  kind: "qbittorrent",
  name: "qBittorrent",
  path_mappings: [],
  unread_since: null,
  indexer_id: null,
  url: "http://192.168.1.20:8080",
  username: null,
};

function serveWizard({
  setup = {},
  scan = NEVER_SCANNED,
  folders = [],
  clients = [],
  home = makeHomeView(),
}: {
  setup?: Partial<SetupStatusView>;
  scan?: ScanStatusView;
  folders?: RootFolderView[];
  clients?: DownloadClientView[];
  home?: ReturnType<typeof makeHomeView>;
} = {}): void {
  server.use(
    http.get("/api/setup/status", () => HttpResponse.json(makeSetupStatus(setup))),
    http.get("/api/library/scan", () => HttpResponse.json(scan)),
    http.get("/api/home", () => HttpResponse.json(home)),
    http.get("/api/root-folders", () => HttpResponse.json(folders)),
    http.get("/api/download-clients", () => HttpResponse.json(clients)),
    http.get("/api/fs/browse", () => HttpResponse.json([])),
  );
}

function renderWizard(queryClient = testQueryClient()) {
  return renderWithProviders(
    <SetupWizardGate phoneActions={<a href="/admin/settings">Settings</a>}>
      <div>home content</div>
    </SetupWizardGate>,
    ["/admin"],
    { queryClient },
  );
}

async function step(title: string): Promise<HTMLElement> {
  const heading = await screen.findByRole("heading", { level: 2, name: title });
  const card = heading.closest("li");
  if (card === null) {
    throw new Error(`no step holds ${title}`);
  }
  return card;
}

function primaries(): (string | null)[] {
  return screen
    .getAllByRole("button")
    .filter((button) => button.getAttribute("data-variant") === "default")
    .map((button) => button.getAttribute("aria-label") ?? button.textContent);
}

// The discard prompt Radix opens on Escape finishes mounting after user-event's
// act() scope ends, so the key goes through fireEvent inside an async act().
async function pressEscape(): Promise<void> {
  await act(async () => {
    fireEvent.keyDown(document.activeElement ?? document.body, { key: "Escape" });
  });
}

async function gone(name: string): Promise<void> {
  await waitFor(() => expect(screen.queryByRole("dialog", { name })).toBeNull());
}

describe("the setup wizard", () => {
  it("draws its five steps in the order they depend on each other, in place of Home", async () => {
    serveWizard();
    renderWizard();

    expect(
      await screen.findByRole("heading", { level: 1, name: "Welcome to cider" }),
    ).toBeInTheDocument();
    expect(screen.getByText("Five steps to a working library.")).toBeInTheDocument();
    expect(
      screen
        .getAllByRole("listitem")
        .map((item) => within(item).getByRole("heading", { level: 2 }).textContent),
    ).toEqual([
      "Titles and artwork",
      "Your folders",
      "What you already have",
      "Download client",
      "Sources",
    ]);
    expect(screen.queryByText("home content")).toBeNull();
    expect(screen.getByRole("link", { name: "Settings" })).toBeInTheDocument();
  });

  it("says before the scan runs what it deletes, and holds it until a folder is added", async () => {
    serveWizard();
    renderWizard();

    const scan = await step("What you already have");
    expect(within(scan).getByText(/deletes the other for good\.$/)).toBeInTheDocument();
    expect(await within(scan).findByRole("button", { name: "Scan my library" })).toBeDisabled();
  });

  it.each([
    ["nothing", {}, ["Add key and email"]],
    ["a key", { has_tmdb_key: true }, ["Add Movies folder"]],
    [
      "a key and a folder",
      { has_musicbrainz_contact: true, has_root_folder: true },
      ["Scan my library"],
    ],
    ["all but the scan", WITHOUT_SCAN, ["Finish setup"]],
  ])("has one primary button with %s set", async (_case, setup, expected) => {
    serveWizard({ setup });
    renderWizard();

    await screen.findByRole("button", { name: "Scan my library" });
    expect(primaries()).toEqual(expected);
  });

  it("marks a step done beside its title, and leaves the others operable", async () => {
    serveWizard({ setup: { has_tmdb_key: true, has_indexer: true } });
    renderWizard();

    expect(within(await step("Titles and artwork")).getByText("Done")).toBeInTheDocument();
    expect(within(await step("Sources")).getByText("Done")).toBeInTheDocument();
    expect(within(await step("Download client")).queryByText("Done")).toBeNull();
    expect(screen.getByRole("button", { name: "Add download client" })).toBeEnabled();
  });

  it("skips until the four steps a library needs are done, then finishes, latching either way", async () => {
    const user = userEvent.setup();
    let puts = 0;
    serveWizard();
    server.use(
      http.put("/api/setup/status", () => {
        puts += 1;
        return HttpResponse.json(makeSetupStatus({ completed_at: 1_700_000_000 }));
      }),
    );
    const { unmount } = renderWizard();

    const skip = await screen.findByRole("button", { name: "Skip for now" });
    expect(screen.queryByRole("button", { name: "Finish setup" })).toBeNull();
    await user.click(skip);
    expect(await screen.findByText("home content")).toBeInTheDocument();
    unmount();

    serveWizard({ setup: WITHOUT_SCAN });
    server.use(
      http.put("/api/setup/status", () => {
        puts += 1;
        return HttpResponse.json(makeSetupStatus({ completed_at: 1_700_000_000 }));
      }),
    );
    renderWizard();
    const finish = await screen.findByRole("button", { name: "Finish setup" });
    expect(screen.queryByRole("button", { name: "Skip for now" })).toBeNull();
    await user.click(finish);

    expect(await screen.findByText("home content")).toBeInTheDocument();
    expect(puts).toBe(2);
  });

  it("does not render once completion is latched", async () => {
    serveWizard({ setup: { completed_at: 1_700_000_000 } });
    renderWizard();

    expect(await screen.findByText("home content")).toBeInTheDocument();
    expect(screen.queryByText("Welcome to cider")).toBeNull();
  });

  it("does not render for a reader the setup status refuses", async () => {
    server.use(http.get("/api/setup/status", () => new HttpResponse(null, { status: 403 })));
    renderWizard();

    expect(await screen.findByText("home content")).toBeInTheDocument();
    expect(screen.queryByText("Welcome to cider")).toBeNull();
  });

  it("stays while cider restarts and the setup status cannot be read again", async () => {
    let reads = 0;
    serveWizard();
    server.use(
      http.get("/api/setup/status", () => {
        reads += 1;
        return reads === 1
          ? HttpResponse.json(makeSetupStatus())
          : new HttpResponse(null, { status: 502 });
      }),
    );
    const queryClient = testQueryClient();
    renderWizard(queryClient);
    await screen.findByText("Welcome to cider");

    await act(() => queryClient.invalidateQueries({ queryKey: queryKeys.setupStatus() }));

    await waitFor(() => expect(reads).toBeGreaterThan(1));
    expect(screen.getByText("Welcome to cider")).toBeInTheDocument();
    expect(screen.queryByText("home content")).toBeNull();
  });
});

describe("the wizard's folders", () => {
  it("has a row for each library, the added one with its path", async () => {
    serveWizard({ setup: { has_root_folder: true }, folders: [MOVIES] });
    renderWizard();

    const folders = await step("Your folders");
    expect(await within(folders).findByText("/media/movies")).toBeInTheDocument();
    expect(within(folders).getByText("Added")).toBeInTheDocument();
    expect(within(folders).queryByRole("button", { name: "Add Movies folder" })).toBeNull();
    expect(within(folders).getByRole("button", { name: "Add Series folder" })).toBeEnabled();
    expect(within(folders).getByRole("button", { name: "Add Music folder" })).toBeEnabled();
  });

  it("adds a library's folder without asking which library, and marks its row", async () => {
    const user = userEvent.setup();
    const folders: RootFolderView[] = [];
    let body: unknown;
    serveWizard();
    server.use(
      http.get("/api/setup/status", () =>
        HttpResponse.json(makeSetupStatus({ has_root_folder: folders.length > 0 })),
      ),
      http.get("/api/root-folders", () => HttpResponse.json(folders)),
      http.post("/api/root-folders", async ({ request }) => {
        body = await request.json();
        folders.push({ ...MOVIES, media_type: "tv", path: "/media/tv" });
        return HttpResponse.json(folders[0], { status: 201 });
      }),
    );
    renderWizard();

    await user.click(await screen.findByRole("button", { name: "Add Series folder" }));
    const dialog = await screen.findByRole("dialog", { name: "Series folder" });
    expect(within(dialog).queryByRole("combobox")).toBeNull();
    await user.type(within(dialog).getByLabelText("Path"), "/media/tv");
    await user.click(within(dialog).getByRole("button", { name: "Add" }));

    await gone("Series folder");
    expect(body).toEqual({ media_type: "tv", path: "/media/tv" });
    const step2 = await step("Your folders");
    expect(await within(step2).findByText("Done")).toBeInTheDocument();
    expect(within(step2).getByText("/media/tv")).toBeInTheDocument();
  });
});

describe("the wizard's scan", () => {
  it("is done with Settings' own view of the last scan, Review quiet beside it", async () => {
    serveWizard({
      setup: { has_root_folder: true },
      scan: SCANNED,
      home: makeHomeView({
        attention: {
          ...makeHomeView().attention,
          review_pending: { count: 1, labels: ["Home"], this_scan: 1, decided_since_scan: 0 },
        },
      }),
    });
    renderWizard();

    const scan = await step("What you already have");
    expect(await within(scan).findByText("Done")).toBeInTheDocument();
    expect(await within(scan).findByText("1 folder waits for review")).toBeInTheDocument();
    expect(within(scan).getByRole("link", { name: "Review 1 folder" })).toHaveAttribute(
      "data-variant",
      "outline",
    );
    expect(within(scan).getByRole("button", { name: "Scan again" })).toHaveAttribute(
      "data-variant",
      "outline",
    );
  });

  it("shows the writing of names into songs in Settings' own words", async () => {
    serveWizard({
      setup: { has_root_folder: true },
      scan: { ...makeLibraryScanRunning(new Date()), naming: { done: 4210, total: 30_052 } },
    });
    renderWizard();

    const scan = await step("What you already have");
    expect(await within(scan).findByText("Writing names into songs")).toBeInTheDocument();
    expect(within(scan).getByText("4,210 of 30,052")).toBeInTheDocument();
  });

  // A read of the switches' setting would fail the test too: no handler answers it here.
  it.each([
    ["the last scan", SCANNED],
    ["a running scan", { ...SCANNED, state: "running", finished_at: null } as const],
  ])("never offers a switch for the music folders or the songs beside %s", async (_, shown) => {
    serveWizard({ setup: { has_root_folder: true }, scan: shown });
    renderWizard();

    const scan = await step("What you already have");
    expect(await within(scan).findByText(/^(Last scan|Scanning since) /)).toBeInTheDocument();
    expect(screen.queryByRole("switch")).toBeNull();
  });

  it("is not done while the finished scan did not find a folder, and names it", async () => {
    serveWizard({
      setup: { has_root_folder: true },
      scan: {
        ...SCANNED,
        roots: [
          {
            path: "/media/movies",
            media_type: "movies",
            walk: { phase: "not_found" },
            done: 0,
            total: 0,
          },
        ],
      },
    });
    renderWizard();

    const scan = await step("What you already have");
    expect(await within(scan).findByText(/\/media\/movies/)).toBeInTheDocument();
    expect(within(scan).queryByText("Done")).toBeNull();
  });

  it("opens the keys' dialog here for a setting the scan waits for", async () => {
    const user = userEvent.setup();
    serveWizard({ setup: { has_root_folder: true }, scan: makeLibraryScanRunning(new Date()) });
    server.use(http.get("/api/metadata-settings", () => HttpResponse.json(METADATA_SETTINGS)));
    renderWizard();

    const key = await screen.findByRole("button", { name: "Add TMDB key" });
    expect(primaries(), "the scan waits for the key, not for its own step").toEqual([
      "Add key and email",
    ]);
    await user.click(key);

    expect(await screen.findByRole("dialog", { name: "Titles and artwork" })).toBeInTheDocument();
  });

  it("hands the primary button to the next step while it runs", async () => {
    serveWizard({
      setup: { has_tmdb_key: true, has_root_folder: true },
      scan: makeLibraryScanRunning(new Date()),
    });
    renderWizard();

    await screen.findByText(/^Scanning since/);
    expect(primaries()).toEqual(["Add download client"]);
  });

  it("finishes while a scan runs", async () => {
    const user = userEvent.setup();
    serveWizard({ setup: WITHOUT_SCAN, scan: makeLibraryScanRunning(new Date()) });
    server.use(
      http.put("/api/setup/status", () =>
        HttpResponse.json(makeSetupStatus({ completed_at: 1_700_000_000 })),
      ),
    );
    renderWizard();

    await user.click(await screen.findByRole("button", { name: "Finish setup" }));

    expect(await screen.findByText("home content")).toBeInTheDocument();
  });
});

describe("the wizard's download client", () => {
  it("says why a client that is added does not count yet", async () => {
    serveWizard({
      clients: [
        CLIENT,
        { ...CLIENT, id: 2, name: "SABnzbd", health: "unhealthy", unread_since: 1_700_000_000 },
        { ...CLIENT, id: 3, name: "NZBGet", enabled: false },
      ],
    });
    renderWizard();

    const client = await step("Download client");
    expect((await within(client).findByText("qBittorrent")).parentElement).toHaveTextContent(
      "qBittorrentChecking",
    );
    expect(within(client).getByText("SABnzbd").parentElement).toHaveTextContent(
      "SABnzbdNot answering",
    );
    expect(within(client).queryByText("NZBGet")).toBeNull();
    expect(within(client).queryByText("Done")).toBeNull();
  });
});

const METADATA_SETTINGS = {
  has_tmdb_api_key: false,
  musicbrainz_user_agent: null,
  tmdb_region: "US",
  updated_at: 1_700_000_000,
};

const PLEX_SETTINGS = {
  has_token: false,
  url: null,
  movies_section: null,
  series_section: null,
  music_section: null,
  genres_and_covers: false,
  updated_at: 1_700_000_000,
};

function held(): { wait: Promise<void>; release: () => void } {
  let release: () => void = () => {};
  const wait = new Promise<void>((resolve) => {
    release = resolve;
  });
  return { wait, release };
}

describe("the wizard's settings dialogs", () => {
  beforeEach(() => {
    serveWizard();
    server.use(
      http.get("/api/metadata-settings", () => HttpResponse.json(METADATA_SETTINGS)),
      http.get("/api/plex-settings", () => HttpResponse.json(PLEX_SETTINGS)),
      http.get("/api/jellyfin-settings", () => HttpResponse.json(makeJellyfinSettings())),
    );
  });

  async function openDialog(user: ReturnType<typeof userEvent.setup>, button: string) {
    await user.click(await screen.findByRole("button", { name: button }));
    return screen.findByRole("dialog");
  }

  it("asks for the key and the email at once, and closes with the step done once saved", async () => {
    const user = userEvent.setup();
    let saved: unknown;
    server.use(
      http.get("/api/setup/status", () =>
        HttpResponse.json(makeSetupStatus({ has_tmdb_key: saved !== undefined })),
      ),
      http.put("/api/metadata-settings", async ({ request }) => {
        saved = await request.json();
        return HttpResponse.json(METADATA_SETTINGS);
      }),
    );
    renderWizard();

    const dialog = await openDialog(user, "Add key and email");
    expect(dialog).toHaveAccessibleName("Titles and artwork");
    expect(await within(dialog).findByLabelText("Contact email")).toBeInTheDocument();
    expect(within(dialog).getByRole("link", { name: "Get a free key" })).toHaveAttribute(
      "href",
      "https://www.themoviedb.org/settings/api",
    );
    await user.type(within(dialog).getByLabelText("TMDB API key"), "fresh-tmdb-key");
    await user.click(within(dialog).getByRole("button", { name: "Save and restart" }));

    await gone("Titles and artwork");
    expect(saved).toMatchObject({ tmdb_api_key: "fresh-tmdb-key" });
    expect(await within(await step("Titles and artwork")).findByText("Done")).toBeInTheDocument();
  });

  it("holds Plex and Jellyfin in a dialog of their own, optional and with no Done", async () => {
    const user = userEvent.setup();
    renderWizard();

    expect(
      await screen.findByText("Optional. cider refreshes it after each import."),
    ).toBeInTheDocument();
    const dialog = await openDialog(user, "Connect");
    expect(dialog).toHaveAccessibleName("Plex or Jellyfin");
    expect(await within(dialog).findByRole("region", { name: "Plex" })).toBeInTheDocument();
    expect(within(dialog).getByRole("region", { name: "Jellyfin" })).toBeInTheDocument();
    expect(within(dialog).queryByRole("region", { name: "Metadata" })).toBeNull();
  });

  const EDITS = [
    {
      name: "Titles and artwork",
      button: "Add key and email",
      card: null,
      field: "TMDB API key",
      put: "/api/metadata-settings",
      answer: METADATA_SETTINGS,
    },
    {
      name: "Plex or Jellyfin",
      button: "Connect",
      card: null,
      field: "Plex token",
      put: "/api/plex-settings",
      answer: { ...PLEX_SETTINGS, has_token: true },
    },
    {
      name: "Plex or Jellyfin",
      button: "Connect",
      card: /^Jellyfin/,
      field: "Jellyfin API key",
      put: "/api/jellyfin-settings",
      answer: makeJellyfinSettings({ has_api_key: true }),
    },
  ];

  it.each(EDITS)(
    "asks before Esc drops a typed $field, and closes once it is discarded",
    async ({ name, button, card, field }) => {
      const user = userEvent.setup();
      renderWizard();
      const dialog = await openDialog(user, button);
      if (card !== null) {
        await user.click(await within(dialog).findByRole("button", { name: card }));
      }
      await user.type(await within(dialog).findByLabelText(field), "typed");
      await pressEscape();

      await user.click(await screen.findByRole("button", { name: "Keep editing" }));
      expect(screen.getByLabelText(field)).toHaveValue("typed");

      await pressEscape();
      await user.click(await screen.findByRole("button", { name: "Discard" }));
      await gone(name);
    },
  );

  it.each(EDITS)(
    "stays open through Esc while a $field save is in flight",
    async ({ button, card, field, put, answer }) => {
      const user = userEvent.setup();
      const save = held();
      server.use(
        http.put(put, async () => {
          await save.wait;
          return HttpResponse.json(answer);
        }),
      );
      renderWizard();
      const dialog = await openDialog(user, button);
      if (card !== null) {
        await user.click(await within(dialog).findByRole("button", { name: card }));
      }
      const input = await within(dialog).findByLabelText(field);
      await user.type(input, "typed");
      const form = input.closest("form");
      if (form === null) {
        throw new Error("the field is in a form");
      }
      await user.click(within(form).getByRole("button", { name: "Save and restart" }));
      await within(form).findByText("Saving…");

      await pressEscape();

      expect(screen.queryByRole("dialog", { name: "Discard changes?" })).not.toBeInTheDocument();
      expect(dialog).toBeInTheDocument();
      save.release();
      await screen.findByText("Saved. Restarting cider…");
      await waitFor(() => expect(screen.queryByText("Saved. Restarting cider…")).toBeNull());
    },
  );

  it("locks the other server's card while a save restarts cider", async () => {
    const user = userEvent.setup();
    let back = false;
    let polls = 0;
    server.use(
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

    const dialog = await openDialog(user, "Connect");
    await user.type(await within(dialog).findByLabelText("Plex token"), "fresh-plex-token");
    const jellyfin = within(dialog).getByRole("region", { name: "Jellyfin" });
    await user.click(within(dialog).getByRole("button", { name: "Save and restart" }));
    await screen.findByText("Saved. Restarting cider…");

    expect(jellyfin.closest("[inert]")).not.toBeNull();

    back = true;
    await waitFor(() => expect(screen.queryByText("Saved. Restarting cider…")).toBeNull());
    expect(jellyfin.closest("[inert]")).toBeNull();
  });

  it("mounts beside the settings page's cards and editors without claiming their guard ids", async () => {
    const user = userEvent.setup();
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
        <IndexerEditor open={false} onOpenChange={() => {}} guardId="sources.indexers" />
        <DownloadClientEditor
          open={false}
          onOpenChange={() => {}}
          guardId="downloading.download-clients"
        />
        <AddRootFolderDialog open={false} onOpenChange={() => {}} />
      </>,
      ["/admin"],
    );

    await user.click((await screen.findAllByRole("button", { name: "Connect" }))[0]!);
    const dialog = await screen.findByRole("dialog", { name: "Plex or Jellyfin" });
    expect(await within(dialog).findByRole("region", { name: "Plex" })).toBeInTheDocument();
  });
});

describe("the wizard's palette A contrast", () => {
  it("keeps a pending step's number at AA on its tint", async () => {
    serveWizard();
    renderWizard();
    const badge = (await step("Your folders")).querySelector("span[aria-hidden]");
    expectText("pending step number", classesOf(badge), surfaceOf(badge));
  });
});
