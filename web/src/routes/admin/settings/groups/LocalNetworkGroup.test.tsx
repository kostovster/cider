import { describe, expect, it } from "vitest";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { Toaster } from "sonner";

import type { WebhooksSettingsView } from "@/lib/api";
import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import {
  apiError,
  makeJellyfinSettings,
  makeSubtitleSettings,
  SAVED_SUBTITLES,
} from "@/test/fixtures";
import { stubDesktop } from "@/test/music";
import { LocalNetworkGroup } from "@/routes/admin/settings/groups/LocalNetworkGroup";

const LABEL = "Allow local-network addresses";
const GENERIC =
  "Services on your own network (for example qBittorrent or Plex at 192.168.x.x) will become unreachable.";

const SETTINGS: WebhooksSettingsView = {
  allow_private: false,
  import_poll_secs: 10,
  rss_sync_secs: 1800,
  rss_min_recheck_secs: 7200,
  episode_sync_horizon_secs: 172800,
  workers: 8,
  updated_at: 1700000000,
};

interface Backend {
  row: WebhooksSettingsView;
  puts: Array<Record<string, unknown>>;
}

function serveSettings(
  initial: Partial<WebhooksSettingsView> = {},
  put: (body: Record<string, unknown>) => Response | null = () => null,
): Backend {
  const backend: Backend = { row: { ...SETTINGS, ...initial }, puts: [] };
  server.use(
    http.get("/api/webhooks-settings", () => HttpResponse.json(backend.row)),
    http.put("/api/webhooks-settings", async ({ request }) => {
      const body = (await request.json()) as Record<string, unknown>;
      backend.puts.push(body);
      const override = put(body);
      if (override) {
        return override;
      }
      backend.row = { ...backend.row, ...body };
      return HttpResponse.json(backend.row);
    }),
  );
  return backend;
}

interface Lists {
  indexers?: string[];
  downloadClients?: string[];
  plexUrl?: string | null;
  jellyfinUrl?: string | null;
  modelsUrl?: string | null;
  webhooks?: string[];
}

function serveLists({
  indexers = [],
  downloadClients = [],
  plexUrl = null,
  jellyfinUrl = null,
  modelsUrl = null,
  webhooks = [],
}: Lists = {}): { gets: string[] } {
  const reads = { gets: [] as string[] };
  const rows = (prefix: string, urls: string[]) =>
    urls.map((url, index) => ({
      id: index + 1,
      name: `${prefix}-${index + 1}`,
      kind: "torznab",
      url,
      download_client_id: null,
    }));
  server.use(
    http.get("/api/indexers", () => {
      reads.gets.push("indexers");
      return HttpResponse.json(rows("indexer", indexers));
    }),
    http.get("/api/download-clients", () => {
      reads.gets.push("download-clients");
      return HttpResponse.json(rows("client", downloadClients));
    }),
    http.get("/api/plex-settings", () => {
      reads.gets.push("plex-settings");
      return HttpResponse.json({ url: plexUrl, has_token: plexUrl !== null });
    }),
    http.get("/api/jellyfin-settings", () => {
      reads.gets.push("jellyfin-settings");
      return HttpResponse.json(
        makeJellyfinSettings({ url: jellyfinUrl, has_api_key: jellyfinUrl !== null }),
      );
    }),
    http.get("/api/subtitle-settings", () => {
      reads.gets.push("subtitle-settings");
      return HttpResponse.json(makeSubtitleSettings({ url: modelsUrl }));
    }),
    http.get("/api/webhooks", () => {
      reads.gets.push("webhooks");
      return HttpResponse.json(rows("hook", webhooks));
    }),
  );
  return reads;
}

// Nothing but one slskd, its source and its client as the lists serve them.
function serveSlskds({
  source,
  client,
}: {
  source: { url: string; download_client_id: number | null };
  client: { url: string };
}): void {
  serveLists();
  const row = { id: 1, name: "slskd", kind: "soulseek" };
  server.use(
    http.get("/api/indexers", () => HttpResponse.json([{ ...row, ...source }])),
    http.get("/api/download-clients", () => HttpResponse.json([{ ...row, ...client }])),
  );
}

function renderGroup() {
  renderWithProviders(
    <>
      <LocalNetworkGroup />
      <Toaster />
    </>,
  );
}

async function loaded(checked: boolean): Promise<HTMLElement> {
  const toggle = await screen.findByRole("switch", { name: LABEL });
  await waitFor(() => expect(toggle).toBeEnabled());
  expect(toggle).toHaveAttribute("aria-checked", String(checked));
  return toggle;
}

function confirmDialog(title: string): Promise<HTMLElement> {
  return screen.findByRole("dialog", { name: title });
}

describe("LocalNetworkGroup", () => {
  it("loads the stored policy", async () => {
    serveSettings({ allow_private: true });
    serveLists();
    renderGroup();

    await loaded(true);
  });

  it("keeps the switch disabled until the row loads", async () => {
    let open: () => void = () => {};
    const gate = new Promise<void>((resolve) => {
      open = resolve;
    });
    server.use(
      http.get("/api/webhooks-settings", async () => {
        await gate;
        return HttpResponse.json(SETTINGS);
      }),
    );
    serveLists();
    renderGroup();

    expect(await screen.findByRole("switch", { name: LABEL })).toBeDisabled();

    open();
    await loaded(false);
  });

  it("shows a load failure with a retry and never writes the row", async () => {
    let put = false;
    server.use(
      http.get("/api/webhooks-settings", () => apiError(503, "unavailable", "down")),
      http.put("/api/webhooks-settings", () => {
        put = true;
        return HttpResponse.json(SETTINGS);
      }),
    );
    serveLists();
    const user = userEvent.setup();
    renderGroup();

    expect(await screen.findByText("Couldn't load the network settings.")).toBeInTheDocument();
    expect(screen.queryByRole("switch", { name: LABEL })).not.toBeInTheDocument();

    serveSettings();
    await user.click(screen.getByRole("button", { name: "Retry" }));
    await loaded(false);
    expect(put).toBe(false);
  });

  it("says in plain words what the switch allows and exposes no cadence or worker control", async () => {
    serveSettings({ allow_private: true });
    serveLists({ downloadClients: ["http://localhost:8082"] });
    renderGroup();

    const toggle = await loaded(true);
    expect(toggle).toHaveAccessibleDescription(
      "Lets your connections reach this machine and your home network.",
    );
    expect(
      screen.getByText("Cloud-metadata addresses stay blocked either way."),
    ).toBeInTheDocument();
    expect(await screen.findByText("Turned off, these stop working.")).toBeInTheDocument();
    expect(screen.queryByLabelText("Delivery workers")).not.toBeInTheDocument();
    expect(screen.queryByLabelText("Import poll interval (seconds)")).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Details" })).not.toBeInTheDocument();
  });

  it("lists the connections that use it, with their address and where it points", async () => {
    stubDesktop();
    serveSettings({ allow_private: true });
    server.use(
      http.get("/api/indexers", () =>
        HttpResponse.json([
          {
            id: 1,
            name: "Internet Archive",
            kind: "internet_archive",
            url: "https://archive.example",
            download_client_id: null,
          },
        ]),
      ),
      http.get("/api/download-clients", () =>
        HttpResponse.json([
          { id: 1, name: "qBittorrent", kind: "qbittorrent", url: "http://localhost:8082" },
          { id: 2, name: "slskd", kind: "soulseek", url: "http://127.0.0.1:5030" },
        ]),
      ),
      http.get("/api/plex-settings", () =>
        HttpResponse.json({ url: "http://127.0.0.1:32400", has_token: true }),
      ),
      http.get("/api/jellyfin-settings", () => HttpResponse.json(makeJellyfinSettings())),
      http.get("/api/subtitle-settings", () => HttpResponse.json(SAVED_SUBTITLES)),
      http.get("/api/webhooks", () =>
        HttpResponse.json([{ id: 1, name: "enhance-album", url: "http://10.0.4.80:7982/hook" }]),
      ),
    );
    renderGroup();

    const section = await screen.findByRole("region", { name: "Connections that use it 5" });
    const rows = within(section).getAllByRole("listitem");
    expect(rows.map((row) => row.textContent)).toEqual([
      "qBittorrent Download client · localhost:8082This machine",
      "slskd Download client · 127.0.0.1:5030This machine",
      "Plex 127.0.0.1:32400This machine",
      "Subtitle models 192.168.1.10:8086Your network",
      "Webhook enhance-album 10.0.4.80:7982Your network",
    ]);
    expect(rows[3]?.querySelector("svg")).toHaveClass("lucide-captions");
    expect(within(section).getByText("Turned off, these stop working.")).toBeInTheDocument();
  });

  it("lists an slskd that is a source and a download client once, by both roles", async () => {
    serveSettings({ allow_private: true });
    serveSlskds({
      source: { url: "http://127.0.0.1:5030", download_client_id: 1 },
      client: { url: "http://127.0.0.1:5030" },
    });
    const user = userEvent.setup();
    renderGroup();

    const section = await screen.findByRole("region", { name: "Connections that use it 1" });
    const row = within(section).getByRole("listitem");
    expect(row).toHaveTextContent("slskd Source and download client · 127.0.0.1:5030This machine");
    expect(row.querySelector("svg")).toHaveClass("lucide-radio-tower");
    await user.click(await loaded(true));
    expect(await confirmDialog("Block local-network addresses?")).toHaveTextContent(
      "At least 1 of your connections uses local-network addresses and will stop working: slskd.",
    );
  });

  it("tells a source from a download client of the same name by its role and icon", async () => {
    serveSettings({ allow_private: true });
    server.use(
      http.get("/api/indexers", () =>
        HttpResponse.json([
          {
            id: 1,
            name: "slskd",
            kind: "soulseek",
            url: "http://127.0.0.1:5030",
            download_client_id: null,
          },
          {
            id: 2,
            name: "Prowlarr",
            kind: "torznab",
            url: "http://10.0.0.2:9696",
            download_client_id: null,
          },
        ]),
      ),
      http.get("/api/download-clients", () =>
        HttpResponse.json([
          { id: 1, name: "slskd", kind: "soulseek", url: "http://127.0.0.1:5031" },
        ]),
      ),
      http.get("/api/plex-settings", () => HttpResponse.json({ url: null, has_token: false })),
      http.get("/api/jellyfin-settings", () => HttpResponse.json(makeJellyfinSettings())),
      http.get("/api/subtitle-settings", () => HttpResponse.json(makeSubtitleSettings())),
      http.get("/api/webhooks", () => HttpResponse.json([])),
    );
    renderGroup();

    const section = await screen.findByRole("region", { name: "Connections that use it 3" });
    const rows = within(section).getAllByRole("listitem");
    expect(rows.map((row) => row.textContent)).toEqual([
      "slskd Source · 127.0.0.1:5030This machine",
      "Prowlarr Source · 10.0.0.2:9696Your network",
      "slskd Download client · 127.0.0.1:5031This machine",
    ]);
    expect(within(rows[2] as HTMLElement).getByText("127.0.0.1:5031")).toHaveClass("font-mono");
    expect(within(rows[2] as HTMLElement).getByText(/Download client/)).not.toHaveClass(
      "font-mono",
    );
    expect(rows.map((row) => row.querySelector("svg")?.getAttribute("class"))).toEqual([
      expect.stringContaining("lucide-radio-tower"),
      expect.stringContaining("lucide-rss"),
      expect.stringContaining("lucide-download"),
    ]);
  });

  it("drops the list and its clause when nothing uses a local-network address", async () => {
    serveSettings({ allow_private: true });
    serveLists({ indexers: ["https://tracker.example.com"] });
    renderGroup();

    await loaded(true);
    expect(
      await screen.findByText("Cloud-metadata addresses stay blocked either way."),
    ).toBeInTheDocument();
    await waitFor(() => expect(document.querySelector('[data-slot="skeleton"]')).toBeNull());
    expect(screen.queryByRole("region", { name: /Connections that use it/ })).toBeNull();
    expect(screen.queryByText("Turned off, these stop working.")).toBeNull();
  });

  it("says what is not working while the switch is off", async () => {
    serveSettings({ allow_private: false });
    serveLists({ downloadClients: ["http://localhost:8082", "http://qbittorrent:8080"] });
    renderGroup();

    await loaded(false);
    expect(await screen.findByText("While it is off, these cannot work.")).toBeInTheDocument();
    expect(screen.getByRole("region", { name: "Connections that use it 2" })).toBeInTheDocument();
  });

  it("names every list it could not read", async () => {
    serveSettings({ allow_private: true });
    serveLists();
    server.use(
      http.get("/api/indexers", () => apiError(500, "internal", "boom")),
      http.get("/api/subtitle-settings", () => apiError(500, "internal", "boom")),
      http.get("/api/webhooks", () => apiError(500, "internal", "boom")),
    );
    renderGroup();

    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Couldn't read the indexers, the subtitle settings and the webhooks.",
    );
  });

  it("shows a list that cannot be read under the switch, with a retry", async () => {
    serveSettings({ allow_private: true });
    serveLists({ downloadClients: ["http://qbittorrent:8080"] });
    let failing = true;
    server.use(
      http.get("/api/indexers", () =>
        failing ? apiError(500, "internal", "boom") : HttpResponse.json([]),
      ),
    );
    const user = userEvent.setup();
    renderGroup();

    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("Couldn't read your connections");
    expect(alert).toHaveTextContent("Couldn't read the indexers.");
    await loaded(true);

    failing = false;
    await user.click(within(alert).getByRole("button", { name: "Retry" }));
    expect(
      await screen.findByRole("region", { name: "Connections that use it 1" }),
    ).toBeInTheDocument();
  });

  it("confirms before allowing, then echoes the freshly read row's five other fields", async () => {
    const backend = serveSettings();
    serveLists();
    const user = userEvent.setup();
    renderGroup();

    const toggle = await loaded(false);
    // Another tab changed a hidden field after this page loaded the row.
    backend.row = { ...backend.row, workers: 4 };
    await user.click(toggle);
    const dialog = await confirmDialog("Allow local-network addresses?");
    expect(dialog).toHaveTextContent(
      "Indexers, download clients, Plex, Jellyfin and the subtitle models will be able to reach private and loopback addresses (192.168.x.x, 10.x.x.x, localhost); webhooks your network, but not this machine.",
    );
    expect(backend.puts).toHaveLength(0);

    await user.click(within(dialog).getByRole("button", { name: "Allow" }));

    await waitFor(() => expect(backend.puts).toHaveLength(1));
    expect(backend.puts[0]).toEqual({
      allow_private: true,
      import_poll_secs: 10,
      rss_sync_secs: 1800,
      rss_min_recheck_secs: 7200,
      episode_sync_horizon_secs: 172800,
      workers: 4,
    });
    await waitFor(() =>
      expect(screen.getByRole("switch", { name: LABEL })).toHaveAttribute("aria-checked", "true"),
    );
  });

  it("keeps the saved value when the reload after a save fails", async () => {
    const backend = serveSettings();
    serveLists();
    const user = userEvent.setup();
    renderGroup();

    const toggle = await loaded(false);
    let reads = 0;
    server.use(
      http.get("/api/webhooks-settings", () => {
        reads += 1;
        return reads === 1 ? HttpResponse.json(backend.row) : apiError(503, "unavailable", "down");
      }),
    );
    await user.click(toggle);
    const dialog = await confirmDialog("Allow local-network addresses?");
    await user.click(within(dialog).getByRole("button", { name: "Allow" }));

    expect(await screen.findByText("Saved")).toBeInTheDocument();
    expect(reads).toBe(2);
    expect(backend.puts).toHaveLength(1);
    expect(screen.queryByText("Couldn't load the network settings.")).not.toBeInTheDocument();
    expect(screen.getByRole("switch", { name: LABEL })).toHaveAttribute("aria-checked", "true");
  });

  it("shows a rejected save beside the switch and the stored value again", async () => {
    serveSettings({}, () => apiError(400, "invalid", "Rejected policy"));
    serveLists();
    const user = userEvent.setup();
    renderGroup();

    await user.click(await loaded(false));
    const dialog = await confirmDialog("Allow local-network addresses?");
    await user.click(within(dialog).getByRole("button", { name: "Allow" }));

    expect(await screen.findByText("Couldn't save: Rejected policy")).toBeInTheDocument();
    expect(screen.getByRole("switch", { name: LABEL })).toHaveAttribute("aria-checked", "false");
  });

  it("cancelling the confirm writes nothing and leaves the switch alone", async () => {
    const backend = serveSettings();
    serveLists();
    const user = userEvent.setup();
    renderGroup();

    await user.click(await loaded(false));
    const dialog = await confirmDialog("Allow local-network addresses?");
    await user.click(within(dialog).getByRole("button", { name: "Cancel" }));

    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(screen.getByRole("switch", { name: LABEL })).toHaveAttribute("aria-checked", "false");
    expect(backend.puts).toHaveLength(0);
  });

  it("blocking names the listed connections by kind", async () => {
    const backend = serveSettings({ allow_private: true });
    serveLists({
      indexers: ["http://10.0.0.2:9696", "http://10.0.0.3:9117", "https://tracker.example.com"],
      downloadClients: ["http://qbittorrent:8080"],
      plexUrl: "https://plex.example.com",
      webhooks: ["https://hooks.example.com/cider"],
    });
    const user = userEvent.setup();
    renderGroup();

    await screen.findByRole("region", { name: "Connections that use it 3" });
    await user.click(await loaded(true));
    const dialog = await confirmDialog("Block local-network addresses?");
    expect(dialog).toHaveTextContent(
      "At least 3 of your connections use local-network addresses and will stop working: 2 indexers, 1 download client. Health checks will turn red until you allow them again.",
    );

    await user.click(within(dialog).getByRole("button", { name: "Block" }));

    await waitFor(() => expect(backend.puts).toHaveLength(1));
    expect(backend.puts[0]).toMatchObject({ allow_private: false });
  });

  it("names Plex, Jellyfin and webhooks, and says 'uses' for a single connection", async () => {
    serveSettings({ allow_private: true });
    serveLists({ plexUrl: "http://plex.lan:32400" });
    const user = userEvent.setup();
    renderGroup();

    await screen.findByRole("region", { name: "Connections that use it 1" });
    await user.click(await loaded(true));
    expect(await confirmDialog("Block local-network addresses?")).toHaveTextContent(
      "At least 1 of your connections uses local-network addresses and will stop working: Plex.",
    );
  });

  it("the confirm names Jellyfin, the subtitle models and webhooks beside Plex", async () => {
    serveSettings({ allow_private: true });
    serveLists({
      plexUrl: "http://plex.lan:32400",
      jellyfinUrl: "http://10.0.0.30:8096/jellyfin",
      modelsUrl: "http://10.0.0.31:8086/v1",
      webhooks: ["http://[fd00::5]/hook"],
    });
    const user = userEvent.setup();
    renderGroup();

    await screen.findByRole("region", { name: "Connections that use it 4" });
    await user.click(await loaded(true));
    expect(await confirmDialog("Block local-network addresses?")).toHaveTextContent(
      "At least 4 of your connections use local-network addresses and will stop working: Plex, Jellyfin, the subtitle models, 1 webhook.",
    );
  });

  it("falls back to the generic warning when no connection looks local", async () => {
    serveSettings({ allow_private: true });
    serveLists({ indexers: ["https://tracker.example.com"] });
    const user = userEvent.setup();
    renderGroup();

    await loaded(true);
    await waitFor(() => expect(document.querySelector('[data-slot="skeleton"]')).toBeNull());
    await user.click(await loaded(true));
    expect(await confirmDialog("Block local-network addresses?")).toHaveTextContent(GENERIC);
  });

  it("falls back to the generic warning when a list cannot be read", async () => {
    serveSettings({ allow_private: true });
    serveLists({ downloadClients: ["http://qbittorrent:8080"] });
    server.use(http.get("/api/indexers", () => apiError(500, "internal", "boom")));
    const user = userEvent.setup();
    renderGroup();

    await screen.findByRole("alert");
    await user.click(await loaded(true));
    const dialog = await confirmDialog("Block local-network addresses?");
    expect(dialog).toHaveTextContent(GENERIC);
  });

  it("undoing a block confirms the allow again", async () => {
    const backend = serveSettings({ allow_private: true });
    serveLists();
    const user = userEvent.setup();
    renderGroup();

    await user.click(await loaded(true));
    await user.click(
      within(await confirmDialog("Block local-network addresses?")).getByRole("button", {
        name: "Block",
      }),
    );
    await screen.findByText(`${LABEL}: off`);
    await user.click(screen.getByRole("button", { name: "Undo" }));

    const dialog = await confirmDialog("Allow local-network addresses?");
    expect(backend.puts.map((body) => body.allow_private)).toEqual([false]);
    await user.click(within(dialog).getByRole("button", { name: "Allow" }));

    await waitFor(() =>
      expect(backend.puts.map((body) => body.allow_private)).toEqual([false, true]),
    );
  });
});
